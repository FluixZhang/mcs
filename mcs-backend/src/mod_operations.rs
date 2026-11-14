//! Instance-scoped, single-flight metadata synchronisation and diagnostics.
//!
//! The backend owns filesystem/network work and durable event/log publication.
//! Cancellation is cooperative: a task stays active until its backend returns,
//! so a cancelled blocking transaction cannot race a subsequent clear/write.

pub(crate) mod storage;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind { Sync, Diagnose }

impl Kind {
    fn prefix(self) -> &'static str {
        match self { Self::Sync => "modsync", Self::Diagnose => "moddiagnose" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status { Queued, Running, Succeeded, Failed, Cancelled, Interrupted }

impl Status {
    pub fn active(self) -> bool { matches!(self, Self::Queued | Self::Running) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub id: String,
    pub instance_id: String,
    pub kind: Kind,
    pub status: Status,
    pub phase: String,
    pub source: String,
    pub depends_on: Option<String>,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub current_file: Option<String>,
    pub total: usize,
    pub completed: usize,
    pub hashed: usize,
    pub failed: usize,
    pub cancel_requested: bool,
    pub error: Option<String>,
}

impl View {
    pub fn active(&self) -> bool { self.status.active() }
}

#[async_trait]
pub trait Backend: Send + Sync {
    /// Create one operation log and one linked instance event. Failure is fatal.
    async fn begin(&self, task: &View) -> Result<(), String>;
    /// Persist progress and append a real log line; do not generate another event.
    async fn progress(&self, task: &View, line: &str) -> Result<(), String>;
    /// Flush the terminal log and durable task state before publishing completion.
    async fn finish(&self, task: &View) -> Result<(), String>;
    /// Check cancellation before writes; await any blocking writes before return.
    async fn sync(&self, context: &Context) -> Result<(), String>;
    /// Called after successful prerequisite sync, or strict preparation verification of a published snapshot.
    async fn diagnose(&self, context: &Context) -> Result<(), String>;
}

struct Job {
    view: Mutex<View>,
    updates: watch::Sender<View>,
    cancel: watch::Sender<bool>,
    journal: tokio::sync::Mutex<()>,
}

impl Job {
    fn new(instance: &str, kind: Kind, source: &str, dependency: Option<String>) -> Arc<Self> {
        let started_ms = now_ms();
        let view = View {
            id: operation_id(kind.prefix()),
            instance_id: instance.into(), kind, status: Status::Queued,
            phase: if dependency.is_some() { "waiting_sync" } else { "queued" }.into(),
            source: source.into(), depends_on: dependency, started_ms, finished_ms: None,
            current_file: None, total: 0, completed: 0, hashed: 0, failed: 0,
            cancel_requested: false, error: None,
        };
        let (updates, _) = watch::channel(view.clone());
        let (cancel, _) = watch::channel(false);
        Arc::new(Self { view: Mutex::new(view), updates, cancel, journal: tokio::sync::Mutex::new(()) })
    }

    fn view(&self) -> View { self.view.lock().unwrap_or_else(|e| e.into_inner()).clone() }

    fn change(&self, update: impl FnOnce(&mut View)) -> View {
        let mut view = self.view.lock().unwrap_or_else(|e| e.into_inner());
        update(&mut view);
        self.updates.send_replace(view.clone());
        view.clone()
    }

    fn cancel(&self) -> Result<View, String> {
        let mut view = self.view.lock().unwrap_or_else(|e| e.into_inner());
        if !view.active() { return Ok(view.clone()); }
        if matches!(view.phase.as_str(), "saving" | "publishing") { return Err("正在保存操作结果，请稍候".into()); }
        view.cancel_requested = true;
        self.cancel.send_replace(true);
        self.updates.send_replace(view.clone());
        Ok(view.clone())
    }

    async fn cancelled(&self) {
        let mut rx = self.cancel.subscribe();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }

    async fn terminal(&self) -> View {
        let mut rx = self.updates.subscribe();
        let _ = rx.wait_for(|view| !view.active()).await;
        let result = rx.borrow().clone();
        result
    }
}

#[derive(Clone)]
pub struct Context {
    job: Arc<Job>,
    backend: Arc<dyn Backend>,
}

impl Context {
    pub fn view(&self) -> View { self.job.view() }
    pub fn is_cancelled(&self) -> bool { *self.job.cancel.borrow() }
    pub fn checkpoint(&self) -> Result<(), String> {
        if self.is_cancelled() { Err("操作已取消".into()) } else { Ok(()) }
    }
    pub async fn cancelled(&self) { self.job.cancelled().await }

    /// Freeze cancellation admission only across a local atomic publication,
    /// never around network I/O. Accepted cancellation cannot race a commit.
    pub fn publication(&self) -> Result<Publication, String> {
        let mut view = self.job.view.lock().unwrap_or_else(|e| e.into_inner());
        if view.cancel_requested { return Err("操作已取消".into()); }
        let previous = std::mem::replace(&mut view.phase, "publishing".into());
        self.job.updates.send_replace(view.clone());
        Ok(Publication { job: self.job.clone(), previous })
    }
    pub async fn report(&self, line: &str, update: impl FnOnce(&mut View)) -> Result<(), String> {
        let _journal = self.job.journal.lock().await;
        self.checkpoint()?;
        let view = self.job.change(update);
        self.backend.progress(&view, line).await
    }
}
pub struct Publication { job: Arc<Job>, previous: String }
impl Drop for Publication {
    fn drop(&mut self) {
        self.job.change(|view| { if view.phase == "publishing" { view.phase = self.previous.clone(); } });
    }
}

#[derive(Default)]
struct Slots {
    sync: Option<Arc<Job>>,
    diagnose: Option<Arc<Job>>,
}

/// A borrowed prerequisite, not cancellation ownership. Keep both exact jobs
/// alive even if later requests replace the service's latest-task slots.
/// Cancelling an additions request must not cancel a manual/shared native task.
pub(crate) struct PreparationScan {
    sync: Option<Arc<Job>>,
    diagnostic: Arc<Job>,
    /// Creation ownership is decided atomically with single-flight admission.
    /// It is NOT exclusive cancellation ownership: later callers may share jobs.
    pub(crate) owned_sync: bool,
    pub(crate) owned_diagnostic: bool,
}

impl PreparationScan {
    pub(crate) fn view(&self) -> View { self.diagnostic.view() }

    pub(crate) async fn wait(&self) -> Result<(), String> {
        // A cancelled diagnosis may finish before its sync. Drain BOTH jobs.
        let sync = match &self.sync { Some(job) => Some(job.terminal().await), None => None };
        let diagnostic = self.diagnostic.terminal().await;
        for view in sync.into_iter().chain(std::iter::once(diagnostic)) {
            if view.status != Status::Succeeded {
                return Err(format!("必要模组扫描 {} 未成功：{}", view.id,
                    view.error.as_deref().unwrap_or("任务未成功")));
            }
        }
        Ok(())
    }
}

pub struct Service {
    backend: Arc<dyn Backend>,
    instances: Mutex<HashMap<String, Slots>>,
}

impl Service {
    pub fn new(backend: Arc<dyn Backend>) -> Arc<Self> {
        Arc::new(Self { backend, instances: Mutex::new(HashMap::new()) })
    }

    /// Reserve while the application's lifecycle gate protects registration and
    /// deletion. The lock below is held only for short in-memory decisions.
    pub fn sync(self: &Arc<Self>, instance: &str, source: &str) -> Result<View, String> {
        let job = {
            let mut instances = self.instances.lock().unwrap_or_else(|e| e.into_inner());
            let slot = instances.entry(instance.into()).or_default();
            if let Some(job) = slot.sync.as_ref().filter(|job| job.view().active()) {
                return Ok(job.view());
            }
            if slot.diagnose.as_ref().is_some_and(|job| job.view().active()) {
                return Err("模组依赖分析正在进行，请先取消依赖分析".into());
            }
            let job = Job::new(instance, Kind::Sync, source, None);
            slot.sync = Some(job.clone());
            job
        };
        let view = job.view();
        self.launch(job, None);
        Ok(view)
    }

    /// Atomically reserve both prerequisite and diagnostic slots. A diagnostic
    /// reuses an active sync but never trusts a previous sync without rehashing.
    pub fn diagnose(self: &Arc<Self>, instance: &str, source: &str) -> Result<View, String> {
        Ok(self.prepare_scan(instance, source, true)?.view())
    }

    /// `synchronize = false` is only for preparation after strict physical/hash
    /// verification plus a valid revision. Diagnose still rehashes every file.
    pub(crate) fn prepare_scan(self: &Arc<Self>, instance: &str, source: &str, synchronize: bool) -> Result<PreparationScan, String> {
        let (sync, diagnostic, new_sync) = {
            let mut instances = self.instances.lock().unwrap_or_else(|e| e.into_inner());
            let slot = instances.entry(instance.into()).or_default();
            if let Some(job) = slot.diagnose.as_ref().filter(|job| job.view().active()) {
                let sync = match job.view().depends_on {
                    Some(id) => Some(slot.sync.as_ref().filter(|sync| sync.view().id == id)
                        .ok_or("依赖分析的前置同步任务不可用")?.clone()),
                    None => None,
                };
                return Ok(PreparationScan { sync, diagnostic: job.clone(), owned_sync: false, owned_diagnostic: false });
            }
            let (sync, new_sync) = match slot.sync.as_ref().filter(|job| job.view().active()) {
                Some(job) => (Some(job.clone()), false),
                None if synchronize => (Some(Job::new(instance, Kind::Sync, source, None)), true),
                None => (None, false),
            };
            let diagnostic = Job::new(instance, Kind::Diagnose, source, sync.as_ref().map(|job| job.view().id));
            if let Some(sync) = &sync { slot.sync = Some(sync.clone()); }
            slot.diagnose = Some(diagnostic.clone());
            (sync, diagnostic, new_sync)
        };
        let lease = PreparationScan { sync: sync.clone(), diagnostic: diagnostic.clone(), owned_sync: new_sync, owned_diagnostic: true };
        if new_sync { self.launch(sync.as_ref().unwrap().clone(), None); }
        self.launch(diagnostic, sync);
        Ok(lease)
    }

    pub fn current(&self, instance: &str, kind: Kind) -> Option<View> {
        let instances = self.instances.lock().unwrap_or_else(|e| e.into_inner());
        instances.get(instance).and_then(|slot| match kind { Kind::Sync => slot.sync.as_ref(), Kind::Diagnose => slot.diagnose.as_ref() }).map(|job| job.view())
    }

    pub fn is_syncing(&self, instance: &str) -> bool {
        self.current(instance, Kind::Sync).is_some_and(|view| view.active())
    }

    pub fn busy(&self, instance: &str) -> bool {
        self.is_syncing(instance) || self.current(instance, Kind::Diagnose).is_some_and(|view| view.active())
    }
    pub fn forget(&self, instance: &str) {
        let mut instances = self.instances.lock().unwrap_or_else(|error| error.into_inner());
        let busy = instances.get(instance).is_some_and(|slot| [slot.sync.as_ref(), slot.diagnose.as_ref()].into_iter().flatten().any(|job| job.view().active()));
        if !busy { instances.remove(instance); }
    }


    pub fn cancel(&self, instance: &str, id: &str) -> Result<View, String> {
        let instances = self.instances.lock().unwrap_or_else(|e| e.into_inner());
        let slot = instances.get(instance).ok_or("操作不存在")?;
        let job = [slot.sync.as_ref(), slot.diagnose.as_ref()].into_iter().flatten()
            .find(|job| job.view().id == id).ok_or("操作不存在")?;
        job.cancel()
    }

    pub fn cancel_all(&self) {
        let instances = self.instances.lock().unwrap_or_else(|e| e.into_inner());
        for slot in instances.values() {
            for job in [slot.sync.as_ref(), slot.diagnose.as_ref()].into_iter().flatten() { let _ = job.cancel(); }
        }
    }

    pub async fn wait_idle(&self) {
        let jobs: Vec<_> = {
            let instances = self.instances.lock().unwrap_or_else(|e| e.into_inner());
            instances.values().flat_map(|slot| [slot.sync.clone(), slot.diagnose.clone()]).flatten().collect()
        };
        for job in jobs { job.terminal().await; }
    }

    fn launch(self: &Arc<Self>, job: Arc<Job>, dependency: Option<Arc<Job>>) {
        let backend = self.backend.clone();
        tokio::spawn(async move {
            let worker_job = job.clone();
            let worker_backend = backend.clone();
            // Catch worker panics as failures, rather than leaving an eternal
            // active flag and diagnostics waiting forever.
            let result = tokio::spawn(async move {
                run(worker_job, worker_backend, dependency).await
            }).await;
            if let Err(error) = result {
                let mut view = job.view();
                view.status = Status::Failed;
                view.phase = "finished".into();
                view.finished_ms = Some(now_ms());
                view.error = Some(if error.is_panic() { "模组任务异常终止" } else { "模组任务被中断" }.into());
                let _ = backend.finish(&view).await;
                job.change(|state| *state = view.clone());
            }
        });
    }
}

async fn run(job: Arc<Job>, backend: Arc<dyn Backend>, dependency: Option<Arc<Job>>) {
    let context = Context { job: job.clone(), backend: backend.clone() };
    let result = async {
        backend.begin(&job.view()).await?;
        context.checkpoint()?;
        job.change(|view| view.status = Status::Running);
        if let Some(dependency) = dependency {
            context.report("等待模组信息同步", |view| view.phase = "waiting_sync".into()).await?;
            let prerequisite = tokio::select! {
                biased;
                _ = job.cancelled() => return Err("操作已取消".to_string()),
                view = dependency.terminal() => view,
            };
            if prerequisite.status != Status::Succeeded {
                return Err(format!("前置模组信息同步未完成：{}", prerequisite.error.as_deref().unwrap_or("任务未成功")));
            }
        }
        context.checkpoint()?;
        match job.view().kind {
            Kind::Sync => backend.sync(&context).await,
            Kind::Diagnose => backend.diagnose(&context).await,
        }
    }.await;
    // Close cancellation admission before the final durable writes. An accepted
    // cancellation always wins over success, even if work finished concurrently.
    let mut terminal = job.change(|view| view.phase = "saving".into());
    terminal.status = if terminal.cancel_requested { Status::Cancelled }
        else if result.is_ok() { Status::Succeeded } else { Status::Failed };
    terminal.error = if terminal.cancel_requested { Some("操作已取消".into()) } else { result.err() };
    terminal.finished_ms = Some(now_ms());
    terminal.phase = "finished".into();
    terminal.current_file = None;
    if let Err(error) = backend.finish(&terminal).await {
        terminal.status = Status::Failed;
        terminal.error = Some(format!("操作结果未能完整保存：{}", error.chars().take(512).collect::<String>()));
        let _ = backend.finish(&terminal).await;
    }
    job.change(|view| *view = terminal);
}

pub(crate) fn operation_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let counter = ((std::process::id() as u64) << 32) | NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{:020}-{counter:020}", now_ms())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests;
