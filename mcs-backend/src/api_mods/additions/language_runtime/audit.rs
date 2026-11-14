//! Test-only, thread-local accounting. Never records paths, launch values or env.
use std::cell::RefCell;

#[derive(Default, serde::Serialize)]
pub(super) struct Trace {
    pub read_attempts: usize,
    pub bytes_read: u64,
    pub largest_file_allowance: u64,
    pub reasons: std::collections::BTreeSet<&'static str>,
}
thread_local! { static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) }; }
pub(super) fn begin() { TRACE.with(|trace| *trace.borrow_mut() = Some(Trace::default())); }
pub(super) fn end() -> Trace { TRACE.with(|trace| trace.borrow_mut().take().expect("audit must be explicitly started")) }
pub(super) fn attempt(cap: u64) {
    TRACE.with(|trace| { if let Some(trace) = trace.borrow_mut().as_mut() { trace.read_attempts += 1; trace.largest_file_allowance = trace.largest_file_allowance.max(cap); } });
}
pub(super) fn bytes(count: usize) {
    TRACE.with(|trace| { if let Some(trace) = trace.borrow_mut().as_mut() { trace.bytes_read += count as u64; } });
}
pub(super) fn reason(reason: &'static str) {
    TRACE.with(|trace| { if let Some(trace) = trace.borrow_mut().as_mut() { trace.reasons.insert(reason); } });
}
