pub(crate) use crate::common::*;
use corfedo_search::*;
use std::sync::Arc;

/// A pool on which every query with more than one candidate shard fans out.
pub(crate) fn pool(threads: usize, permits: &Arc<Permits>) -> WorkerPool {
    fan_out_pool(threads, permits.source())
}
