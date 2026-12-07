//! The runtime capacity log: a background task that logs the node's request, load, cache and
//! memory activity at a fixed interval, skipping a sample while another operation holds node state.
use super::{LoadState, Node, State};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// The node logs its runtime capacity this often.
const CAPACITY_LOG_INTERVAL: Duration = Duration::from_secs(5);

impl Node {
    /// Logs the node's runtime capacity every `CAPACITY_LOG_INTERVAL`. A sample is skipped
    /// while publication holds node state.
    pub(super) async fn run_capacity_log(self: Arc<Self>, stop: CancellationToken) {
        let mut tick = tokio::time::interval(CAPACITY_LOG_INTERVAL);
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tick.tick() => {}
            }
            if let Ok(s) = self.state.try_lock() {
                self.log_runtime_capacity(&s);
            }
        }
    }

    fn log_runtime_capacity(&self, s: &State) {
        let memory = self.memory.usage();
        let overlap = self.overlap.usage();
        let (active, queued) = self.compute.activity();
        let (ranking, ranking_queued) = self.ranking.activity();
        let current = s
            .tasks
            .values()
            .filter(|t| t.state == LoadState::Running)
            .count();
        tracing::info!(
            corfedo_active_requests = active,
            corfedo_queued_requests = queued,
            corfedo_active_ranking_requests = ranking,
            corfedo_queued_ranking_requests = ranking_queued,
            corfedo_desired = s.tasks.len(),
            corfedo_loads = self.running.load(Ordering::Acquire),
            corfedo_draining = self.running.load(Ordering::Acquire).saturating_sub(current),
            corfedo_cached = s.cache.len(),
            corfedo_retired_cache = s.retired_cache.len(),
            corfedo_reserved_bytes = self.reserved.load(Ordering::Acquire),
            corfedo_memory_charged = memory.used,
            corfedo_mapped_bytes = self.mapped_bytes(),
            corfedo_memory_peak = memory.peak,
            corfedo_memory_classes = ?memory.classes,
            corfedo_overlap_charged = overlap.used,
            corfedo_overlap_peak = overlap.peak,
            corfedo_cache_bytes = s.cache_bytes(),
            "runtime capacity"
        );
    }
}
