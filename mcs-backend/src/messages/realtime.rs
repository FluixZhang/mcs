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
    pending: Mutex<Option<(Vec<GameMessage>, usize)>>,
    ring: Mutex<(u64, usize, VecDeque<(StoredBatch, usize)>)>,
    changed: tokio::sync::watch::Sender<u64>,
    disk: Mutex<Option<std::sync::mpsc::SyncSender<StoredBatch>>>,
    // One reserved slot for the last partial batch, consumed after the FIFO drains.
    final_batch: Arc<Mutex<Option<StoredBatch>>>,
    writer_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub dropped: AtomicU64,
    pub storage_failed: Arc<AtomicBool>,
}
impl MessageCapture {
    pub fn unavailable(run_id: String) -> Arc<Self> {
        let (changed, _) = tokio::sync::watch::channel(0);
        let capture = Arc::new(Self {
            run_id,
            config: MessageConfig::default(),
            pending: Mutex::new(Some((Vec::new(), 0))),
            ring: Mutex::new((0, 0, VecDeque::new())),
            changed,
            disk: Mutex::new(None),
            final_batch: Arc::default(),
            writer_task: Default::default(),
            dropped: AtomicU64::new(0),
            storage_failed: Arc::new(AtomicBool::new(true)),
        });
        Self::start_batch_timer(&capture);
        capture
    }
    pub fn new(mut writer: MessageWriter) -> Arc<Self> {
        let (disk, rx) = std::sync::mpsc::sync_channel::<StoredBatch>(16);
        let (changed, _) = tokio::sync::watch::channel(0);
        let storage_failed = Arc::new(AtomicBool::new(false));
        let failed = storage_failed.clone();
        let final_batch: Arc<Mutex<Option<StoredBatch>>> = Arc::default();
        let tail = final_batch.clone();
        let run_id = writer.run_id.clone();
        let config = writer.config.clone();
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
            if let Some(batch) = tail.lock().unwrap().take() {
                if writer.append_stored(&batch).is_err() || writer.failed {
                    failed.store(true, Relaxed);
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
        let capture = Arc::new(Self {
            run_id,
            config,
            pending: Mutex::new(Some((Vec::new(), 0))),
            ring: Mutex::new((0, 0, VecDeque::new())),
            changed,
            disk: Mutex::new(Some(disk)),
            final_batch,
            writer_task: tokio::sync::Mutex::new(Some(task)),
            dropped: AtomicU64::new(0),
            storage_failed,
        });
        Self::start_batch_timer(&capture);
        capture
    }
    fn start_batch_timer(capture: &Arc<Self>) {
        let weak = Arc::downgrade(capture);
        let interval = std::time::Duration::from_millis(capture.config.batch_interval_ms);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(capture) = weak.upgrade() else { break };
                let mut guard = capture.pending.lock().unwrap();
                let Some(pending) = guard.as_mut() else { break };
                capture.flush_pending(pending, false);
            }
        });
    }
    pub fn ingest(&self, message: GameMessage) {
        let size = serde_json::to_vec(&message).map_or(0, |bytes| bytes.len());
        let mut pending = self.pending.lock().unwrap();
        let Some(pending) = pending.as_mut() else { return };
        pending.0.push(message);
        pending.1 += size;
        if pending.0.len() >= MAX_BATCH || pending.1 >= 256 * 1024 {
            self.flush_pending(pending, false);
        }
    }
    pub fn flush(&self) {
        if let Some(pending) = self.pending.lock().unwrap().as_mut() {
            self.flush_pending(pending, false);
        }
    }
    fn flush_pending(&self, pending: &mut (Vec<GameMessage>, usize), final_flush: bool) {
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
        if final_flush && self.disk.lock().unwrap().is_some() {
            *self.final_batch.lock().unwrap() = Some(stored.clone());
        } else if self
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
        let mut guard = self.pending.lock().unwrap();
        if let Some(mut pending) = guard.take() {
            self.flush_pending(&mut pending, true);
            self.disk.lock().unwrap().take();
        }
    }
    pub async fn finish(&self) {
        self.close();
        // Keep the handle until completion, even if a waiter is cancelled.
        let mut guard = self.writer_task.lock().await;
        if let Some(task) = guard.as_mut() {
            if task.await.is_err() {
                self.storage_failed.store(true, Relaxed);
            }
            guard.take();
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
