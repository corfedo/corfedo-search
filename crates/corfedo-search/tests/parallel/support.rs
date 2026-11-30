pub(crate) use crate::common::*;
use corfedo_search::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Grants every permit and records how many are held.
#[derive(Default)]
pub(crate) struct Permits {
    pub(crate) granted: AtomicUsize,
    pub(crate) held: AtomicUsize,
    pub(crate) max_held: AtomicUsize,
    pub(crate) deny: AtomicBool,
}

struct Permit(Arc<Permits>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Permits {
    pub(crate) fn source(self: &Arc<Self>) -> PermitSource {
        let permits = self.clone();
        Box::new(move || {
            if permits.deny.load(Ordering::Acquire) {
                return None;
            }
            permits.granted.fetch_add(1, Ordering::AcqRel);
            let held = permits.held.fetch_add(1, Ordering::AcqRel) + 1;
            permits.max_held.fetch_max(held, Ordering::AcqRel);
            Some(Box::new(Permit(permits.clone())) as Box<dyn Send>)
        })
    }
}

/// A pool on which every query with more than one candidate shard fans out.
pub(crate) fn pool(threads: usize, permits: &Arc<Permits>) -> WorkerPool {
    fan_out_pool(threads, permits.source())
}
