use super::*;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
};

/// A bounded in-memory stream, independent of the bounded disk writer queue.
/// Idle clients wait on notifications; they never reread archives on a timer.
pub struct MessageCapture {
    pub run_id: String,
    pub config: MessageConfig,
    pending: Mutex<(Vec<GameMessage>, usize)>,
    ring: Mutex<(u64, usize, VecDeque<(StoredBatch, usize)>)>,
    changed: tokio::sync::watch::Sender<u64>,
    disk: Mutex<Option<std::sync::mpsc::SyncSender<StoredBatch>>>,
    writer_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub dropped: AtomicU64,
    pub storage_failed: Arc<AtomicBool>,
}
impl MessageCapture {
    pub fn unavailable(run_id: String) -> Arc<Self> {
        let (changed, _) = tokio::sync::watch::channel(0);
        let capture = Arc::new(Self {
            run_id,
            config: MessageConfig::default(),
            pending: Mutex::new((Vec::new(), 0)),
            ring: Mutex::new((0, 0, VecDeque::new())),
            changed,
            disk: Mutex::new(None),
            writer_task: Mutex::new(None),
            dropped: AtomicU64::new(0),
            storage_failed: Arc::new(AtomicBool::new(true)),
        });
        let weak = Arc::downgrade(&capture);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let Some(capture) = weak.upgrade() else { break };
                capture.flush();
            }
        });
        capture
    }
    pub fn new(mut writer: MessageWriter) -> Arc<Self> {
        let (disk, rx) = std::sync::mpsc::sync_channel::<StoredBatch>(16);
        let (changed, _) = tokio::sync::watch::channel(0);
        let storage_failed = Arc::new(AtomicBool::new(false));
        let failed = storage_failed.clone();
        let capture = Arc::new(Self {
            run_id: writer.run_id.clone(),
            config: writer.config.clone(),
            pending: Mutex::new((Vec::new(), 0)),
            ring: Mutex::new((0, 0, VecDeque::new())),
            changed,
            disk: Mutex::new(Some(disk)),
            writer_task: Mutex::new(None),
            dropped: AtomicU64::new(0),
            storage_failed,
        });
        let task = tokio::task::spawn_blocking(move || {
            let mut last_flush = std::time::Instant::now();
            loop {
                match rx.recv_timeout(
                    std::time::Duration::from_secs(2).saturating_sub(last_flush.elapsed()),
                ) {
                    Ok(batch) => {
                        if writer.append_stored(&batch).is_err() || writer.failed {
                            failed.store(true, Relaxed);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (),
                }
                if last_flush.elapsed() >= std::time::Duration::from_secs(2) {
                    if writer.flush_buffer().is_err() {
                        writer.failed = true;
                        failed.store(true, Relaxed);
                    }
                    last_flush = std::time::Instant::now();
                }
            }
            if writer
                .flush_buffer()
                .and_then(|_| writer.file.sync_data())
                .is_err()
            {
                failed.store(true, Relaxed);
            }
        });
        *capture.writer_task.lock().unwrap() = Some(task);
        let weak = Arc::downgrade(&capture);
        let interval = std::time::Duration::from_millis(capture.config.batch_interval_ms);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(capture) = weak.upgrade() else { break };
                capture.flush();
                if capture.disk.lock().unwrap().is_none() {
                    break;
                }
            }
        });
        capture
    }
    pub fn ingest(&self, message: GameMessage) {
        let size = serde_json::to_vec(&message).map_or(0, |bytes| bytes.len());
        let mut pending = self.pending.lock().unwrap();
        pending.0.push(message);
        pending.1 += size;
        if pending.0.len() >= MAX_BATCH || pending.1 >= 256 * 1024 {
            self.flush_pending(&mut pending);
        }
    }
    pub fn flush(&self) {
        self.flush_pending(&mut self.pending.lock().unwrap());
    }
    fn flush_pending(&self, pending: &mut (Vec<GameMessage>, usize)) {
        if pending.0.is_empty() {
            return;
        }
        pending.1 = 0;
        let messages = std::mem::take(&mut pending.0);
        let mut ring = self.ring.lock().unwrap();
        ring.0 += 1;
        let stored = StoredBatch {
            run_id: self.run_id.clone(),
            sequence: ring.0,
            batch: MessageBatch {
                messages,
                dropped: 0,
            },
        };
        let size = serde_json::to_vec(&stored).map_or(0, |b| b.len());
        if self
            .disk
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|tx| tx.try_send(stored.clone()).is_err())
        {
            self.dropped
                .fetch_add(stored.batch.messages.len() as u64, Relaxed);
            self.storage_failed.store(true, Relaxed);
        }
        ring.1 += size;
        ring.2.push_back((stored, size));
        while ring.2.len() > 128 || (ring.1 > 2 * 1024 * 1024 && ring.2.len() > 1) {
            if let Some((_, size)) = ring.2.pop_front() {
                ring.1 = ring.1.saturating_sub(size);
            } else {
                break;
            }
        }
        self.changed.send_replace(ring.0);
    }
    pub fn close(&self) {
        self.flush();
        self.disk.lock().unwrap().take();
    }
    pub async fn finish(&self) {
        self.close();
        let task = self.writer_task.lock().unwrap().take();
        if let Some(task) = task {
            if !matches!(
                tokio::time::timeout(std::time::Duration::from_secs(5), task).await,
                Ok(Ok(()))
            ) {
                self.storage_failed.store(true, Relaxed);
            }
        }
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }
    pub fn snapshot(&self, after: u64, limit: usize) -> Vec<StoredBatch> {
        let ring = self.ring.lock().unwrap();
        let limit = limit.clamp(1, 100);
        let skip = if after == 0 {
            ring.2.len().saturating_sub(limit)
        } else {
            0
        };
        ring.2
            .iter()
            .skip(skip)
            .filter(|(b, _)| b.sequence > after)
            .take(limit)
            .map(|(b, _)| b.clone())
            .collect()
    }
}
impl Drop for MessageCapture {
    fn drop(&mut self) {
        self.close();
    }
}
