//! Operation-scoped acquisition metadata accounting. Ordinary catalog browsing
//! has no scope. Clones of a scoped Catalog share both operation and batch caps.
use super::{Error, StatusCode};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(crate) struct BatchBudget(Arc<Mutex<Usage>>);
#[derive(Default)]
struct Usage { attempts: usize, bytes: usize }
#[derive(Clone)]
pub(crate) struct AcquisitionBudget {
    operation: Arc<Mutex<Usage>>,
    batch: BatchBudget,
}
impl BatchBudget {
    pub(crate) fn operation(&self) -> AcquisitionBudget {
        AcquisitionBudget { operation: Arc::new(Mutex::new(Usage::default())), batch: self.clone() }
    }
}
impl AcquisitionBudget {
    fn names_have_headroom(&self) -> bool {
        let batch = self.batch.0.lock().unwrap_or_else(|e| e.into_inner());
        let operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        operation.attempts < 56 && operation.bytes <= 24 * 1024 * 1024
            && batch.attempts < 248 && batch.bytes <= 120 * 1024 * 1024
    }
    pub(super) fn charge(&self, attempts: usize, bytes: usize) -> Result<(), Error> {
        // Fixed lock ordering; rejected work remains charged, never refunded.
        let mut batch = self.batch.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        for usage in [&mut *batch, &mut *operation] {
            usage.attempts = usage.attempts.saturating_add(attempts);
            usage.bytes = usage.bytes.saturating_add(bytes);
        }
        if operation.attempts > 64 || operation.bytes > 32 * 1024 * 1024
            || batch.attempts > 256 || batch.bytes > 128 * 1024 * 1024 {
            return Err(Error { status: StatusCode::CONFLICT,
                message: "catalog_metadata_budget_exceeded", retry: None });
        }
        Ok(())
    }
}
impl super::Catalog {
    pub(crate) fn acquisition_names_have_headroom(&self) -> bool {
        self.acquisition_budget.as_ref().is_some_and(AcquisitionBudget::names_have_headroom)
    }
    pub(crate) fn with_acquisition_budget(&self, batch: &BatchBudget) -> Self {
        let mut catalog = self.clone();
        catalog.acquisition_budget = Some(batch.operation());
        catalog
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attempts_are_shared_by_clones_and_batch_is_not_reset_by_new_operations() {
        let batch = BatchBudget::default();
        for _ in 0..4 {
            let operation = batch.operation();
            for _ in 0..64 { operation.clone().charge(1, 0).unwrap(); }
        }
        assert!(batch.operation().charge(1, 0).is_err());
        let operation = BatchBudget::default().operation();
        for _ in 0..64 { operation.charge(1, 0).unwrap(); }
        assert!(operation.charge(1, 0).is_err());
    }
    #[test]
    fn byte_limit_counts_cached_payloads_and_stream_chunks() {
        let operation = BatchBudget::default().operation();
        operation.charge(0, 32 * 1024 * 1024).unwrap();
        assert!(operation.charge(0, 1).is_err());
        assert!(operation.charge(0, 0).is_err());
    }
}
