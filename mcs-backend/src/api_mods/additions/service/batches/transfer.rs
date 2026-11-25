//! Per-file counters are live telemetry, never a durable transfer or verification receipt.
use super::types::Progress;
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Sample { received: u64, total: Option<u64> }

impl Sample {
    pub fn message(self, filename: &str) -> String {
        let mb = |bytes| format!("{:.2} MB", bytes as f64 / 1_000_000.0);
        format!("下载 {filename}：{} / {}", mb(self.received), self.total.map(mb).unwrap_or_else(|| "总量未知".into()))
    }
}

#[derive(Default)]
pub(super) struct FileBytes(Mutex<Option<Sample>>);
impl FileBytes {
    /// Fetcher offsets already account for accepted ranges and full-body restarts.
    /// The fetcher's zero total sentinel means unknown, not a zero-byte file.
    pub fn update(&self, received: u64, total: u64) {
        *self.0.lock().unwrap() = Some(Sample { received, total: (total != 0).then_some(total) });
    }
    pub fn sample(&self) -> Option<Sample> { *self.0.lock().unwrap() }
}

/// Own the timer and download together. Log writes drain inline, so cancellation
/// cannot leave a detached writer appending after a task's terminal footer.
/// Only changed samples are written, plus the last sample even for a fast file.
pub(super) async fn monitor<F, T, L>(fetch: F, bytes: &FileBytes, mut cancel: tokio::sync::watch::Receiver<bool>,
    mut log: impl FnMut(Sample) -> L) -> Result<T, String>
where F: std::future::Future<Output = T>, L: std::future::Future<Output = ()> {
    tokio::pin!(fetch);
    let mut last = None;
    loop {
        let done = tokio::select! {
            biased;
            _ = async { let _ = cancel.wait_for(|v| *v).await; } => {
                // The same signal reaches the downloader. It interrupts network
                // waits itself, but must drain already-started file writes.
                fetch.await;
                return Err("操作已取消".into());
            }
            result = &mut fetch => Some(result),
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => None,
        };
        if let Some(sample) = bytes.sample().filter(|s| Some(*s) != last) {
            log(sample).await;
            last = Some(sample);
        }
        if let Some(result) = done { return Ok(result); }
    }
}

#[derive(Default)]
pub(super) struct LiveTransfer(Mutex<Option<(String, Weak<FileBytes>)>>);
impl LiveTransfer {
    pub(super) fn counters(&self) -> Option<(u64, Option<u64>)> {
        self.0.lock().unwrap().as_ref()?.1.upgrade()?.sample().map(|s| (s.received, s.total))
    }
    pub fn begin(&self, filename: &str) -> Arc<FileBytes> {
        let bytes = Arc::new(FileBytes::default());
        *self.0.lock().unwrap() = Some((filename.into(), Arc::downgrade(&bytes)));
        bytes
    }
    pub fn project(&self, view: &mut Progress) {
        let transfer = self.0.lock().unwrap();
        let sample = transfer.as_ref().filter(|(name, _)| Some(name) == view.current_file.as_ref())
            .and_then(|(_, weak)| weak.upgrade()).and_then(|bytes| bytes.sample());
        view.current_file_received_bytes = sample.map(|s| s.received);
        view.current_file_total_bytes = sample.and_then(|s| s.total);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn coalesces_chunks_skips_stalls_and_flushes_final_sample() {
        use std::time::Duration;
        let bytes = FileBytes::default();
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let mut log = Vec::new();
        let fetch = async {
            for offset in 1..=100 { bytes.update(offset, 0); }
            tokio::time::sleep(Duration::from_secs(7)).await;
            bytes.update(101, 0);
        };
        monitor(fetch, &bytes, rx, |sample| { log.push(sample.received); std::future::ready(()) }).await.unwrap();
        assert_eq!(log, [100, 101]);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_drains_started_work_without_another_log_tick() {
        let bytes = FileBytes::default();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let drained = std::cell::Cell::new(false);
        let fetch = async {
            bytes.update(7, 12);
            tx.send(true).unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            drained.set(true);
        };
        let start = tokio::time::Instant::now();
        let result = monitor(fetch, &bytes, rx, |_| async { panic!("late progress") }).await;
        assert!(result.is_err());
        assert!(drained.get());
        assert_eq!(tokio::time::Instant::now() - start, std::time::Duration::from_millis(100));
    }

    #[test]
    fn offsets_reset_and_only_active_matching_file_is_projected() {
        let live = LiveTransfer::default();
        let one = live.begin("one.jar");
        let mut view = Progress { current_file: Some("one.jar".into()), ..Default::default() };
        one.update(3_000_000, 0);
        live.project(&mut view);
        assert_eq!(view.current_file_received_bytes, Some(3_000_000));
        assert!(view.current_file_total_bytes.is_none());
        assert_eq!(one.sample().unwrap().message("one.jar"), "下载 one.jar：3.00 MB / 总量未知");
        one.update(0, 4_000_000); // server declined range; the old prefix was discarded
        live.project(&mut view);
        assert_eq!(view.current_file_received_bytes, Some(0));
        assert_eq!(one.sample().unwrap().message("one.jar"), "下载 one.jar：0.00 MB / 4.00 MB");
        let two = live.begin("two.jar");
        two.update(8, 10);
        live.project(&mut view);
        assert!(view.current_file_received_bytes.is_none());
        view.current_file = Some("two.jar".into());
        live.project(&mut view);
        assert_eq!(view.current_file_received_bytes, Some(8));
        drop(two); // ordinary completion, cancellation or unwinding
        live.project(&mut view);
        let json = serde_json::to_value(&view).unwrap();
        assert!(json.get("current_file_received_bytes").is_none() && json.get("current_file_total_bytes").is_none());
    }
}
