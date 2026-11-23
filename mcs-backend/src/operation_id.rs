//! Identifiers shared by operation journals, log names and staged file writes.
//! Keep the on-disk format independent of the operation's owning subsystem.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn operation_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let counter = ((std::process::id() as u64) << 32) | NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{:020}-{counter:020}", now_ms())
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0)
}
