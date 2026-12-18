use super::ChannelError;
use crate::records::SourceHandle;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const PROJECT_INGRESS_BYTES: usize = 64 * 1024 * 1024;
const SOURCE_CONNECTIONS: usize = 8;

#[derive(Default)]
pub(super) struct Budget {
    used: AtomicUsize,
    sources: Mutex<HashMap<(String, String), Weak<Connections>>>,
}

pub(super) struct Reservation {
    budget: Arc<Budget>,
    bytes: usize,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

pub(super) fn project_budget(source: &SourceHandle) -> Arc<Budget> {
    static BUDGETS: OnceLock<Mutex<HashMap<std::path::PathBuf, Weak<Budget>>>> = OnceLock::new();
    let mut budgets = BUDGETS
        .get_or_init(Mutex::default)
        .lock()
        .expect("ingress budgets");
    budgets.retain(|_, budget| budget.strong_count() > 0);
    let key = source.project().directory().to_path_buf();
    if let Some(budget) = budgets.get(&key).and_then(Weak::upgrade) {
        return budget;
    }
    let budget = Arc::new(Budget::default());
    budgets.insert(key, Arc::downgrade(&budget));
    budget
}

impl Budget {
    pub(super) fn source_connections(&self, source: &SourceHandle) -> Arc<Connections> {
        let mut sources = self.sources.lock().expect("source ingress limits");
        sources.retain(|_, count| count.strong_count() > 0);
        let key = (source.run().id, source.id().to_owned());
        if let Some(count) = sources.get(&key).and_then(Weak::upgrade) {
            return count;
        }
        let count = Arc::new(Connections::default());
        sources.insert(key, Arc::downgrade(&count));
        count
    }

    pub(super) fn reserve(self: &Arc<Self>, bytes: usize) -> Result<Reservation, ChannelError> {
        self.used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|n| *n <= PROJECT_INGRESS_BYTES)
            })
            .map_err(|_| ChannelError::Invalid("project ingress budget exhausted"))?;
        Ok(Reservation {
            budget: self.clone(),
            bytes,
        })
    }
}

#[derive(Default)]
pub(super) struct Connections {
    active: AtomicUsize,
}

pub(super) struct Slot(Arc<Connections>);

impl Connections {
    pub(super) fn acquire(self: &Arc<Self>) -> Result<Slot, ChannelError> {
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < SOURCE_CONNECTIONS).then_some(count + 1)
            })
            .map_err(|_| ChannelError::Invalid("source connection limit reached"))?;
        Ok(Slot(self.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_ingress_charges_live_frames_and_releases_exactly_their_bytes() {
        let budget = Arc::new(Budget::default());
        let head = budget.reserve(PROJECT_INGRESS_BYTES - 1).unwrap();
        let tail = budget.reserve(1).unwrap();
        assert!(budget.reserve(1).is_err());
        drop(tail);
        assert!(budget.reserve(2).is_err());
        let last = budget.reserve(1).unwrap();
        drop(head);
        assert!(budget.reserve(PROJECT_INGRESS_BYTES).is_err());
        drop(last);
        budget.reserve(PROJECT_INGRESS_BYTES).unwrap();
    }
}
