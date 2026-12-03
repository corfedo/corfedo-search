//! Superindex compaction: a background task that merges a tenant's segments in tiers, runs full
//! compactions once the tenant's shard set is quiet, and rewrites segments of removed shards when
//! a load waits for memory. Commits are ordered with reconciliation by the node state lock.
use super::Node;
use corfedo_model::*;
use corfedo_search::registry::{Compaction, ShardRegistry};
use corfedo_search::superindex::{Segment, Superindex};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak, atomic::Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

impl Node {
    /// The current serving view's shard registry.
    fn registry(&self) -> Arc<ShardRegistry> {
        self.serving().search.registry().clone()
    }

    /// Superindex maintenance, off the load path: loads keep starting and finishing while a
    /// compaction runs, and its result is rebased onto shards installed or removed meanwhile.
    /// A load that waits for memory wakes it to reclaim removed shards' segments.
    pub(super) async fn run_compactor(self: Arc<Self>, stop: CancellationToken) {
        let mut tick =
            tokio::time::interval(Duration::from_millis(self.config.compaction_ms.into()));
        let mut state = Compactor::default();
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tick.tick() => {}
                _ = self.compaction.notified() => {}
            }
            let this = self.clone();
            match tokio::task::spawn_blocking(move || {
                this.compact(&mut state);
                state
            })
            .await
            {
                Ok(next) => state = next,
                Err(error) => {
                    tracing::error!(name: "corfedo_superindex_compaction_failed", %error,
                        "superindex compaction stopped");
                    break;
                }
            }
        }
    }

    /// While a tenant's shards are being installed or removed, only segments of similar size
    /// are merged, so a shard is rewritten a few times instead of with every compaction. A full
    /// compaction, which also drops removed ordinals, waits until the tenant's shard set has
    /// not changed for `QUIET_COMPACTION`, or until removed ordinals are half of the universe,
    /// and runs only for a tenant whose segments fit the compaction reserve. When a load waits
    /// for memory, every segment that holds removed shards is rewritten first. Refused work is
    /// not selected again until its inputs change.
    fn compact(&self, state: &mut Compactor) {
        let reclaim = self.reclaim.swap(false, Ordering::AcqRel);
        let tenants: BTreeSet<_> = {
            let s = self.state.lock().expect("node state");
            let serving = self.serving();
            if !serving.confirmed || serving.shutdown {
                return;
            }
            s.tasks
                .values()
                .flat_map(|t| t.references.iter().map(|a| a.content().tenant_id))
                .collect()
        };
        let now = tokio::time::Instant::now();
        state.seen.retain(|t, _| tenants.contains(t));
        state.refused.retain(|t, _| tenants.contains(t));
        state.refused_full.retain(|t, _| tenants.contains(t));
        for tenant in tenants {
            let refused = state.refused.entry(tenant).or_default();
            // Work is selected from the current registry, which reconciliation replaces, so
            // that it sees the compactions committed before it.
            if reclaim {
                let index = self.registry().snapshot(tenant).superindex().clone();
                for segment in index.segments() {
                    if index.live_shards(segment) < segment.shard_ordinals().len()
                        && !refused.contains(std::slice::from_ref(segment))
                    {
                        self.run_compaction(tenant, Compaction::Rewrite(segment.clone()), refused);
                    }
                }
            }
            let base = self.registry().snapshot(tenant);
            let index = base.superindex();
            refused.retain(index);
            let signature = (index.ordinal_universe(), index.len());
            let since = match state.seen.get(&tenant) {
                Some((s, at)) if *s == signature => *at,
                _ => {
                    state.seen.insert(tenant, (signature, now));
                    now
                }
            };
            // The merge scratch maps every ordinal of the universe.
            let cap = self.config.compaction_reserve().saturating_sub(
                u64::from(index.ordinal_universe()) * size_of::<Option<u32>>() as u64,
            );
            let removed = index.ordinal_universe() as usize - index.len();
            let compaction = if let Some(inputs) = tiered_merge(index, cap, refused) {
                Compaction::Merge(inputs)
            } else if (index.segment_count() > 1 || removed > 0)
                && (now.duration_since(since) >= QUIET_COMPACTION
                    || 2 * removed > index.ordinal_universe() as usize)
                && index.merge_bytes() <= cap
                && state.refused_full.get(&tenant) != Some(&signature)
            {
                Compaction::Full
            } else {
                continue;
            };
            let full = matches!(compaction, Compaction::Full);
            if !self.run_compaction(tenant, compaction, refused) && full {
                state.refused_full.insert(tenant, signature);
            }
        }
    }

    /// Prepares and commits one compaction of the tenant's current snapshot. Returns false when
    /// the compaction was refused; refused merges and rewrites are also recorded in `refused`.
    fn run_compaction(
        &self,
        tenant: TenantId,
        compaction: Compaction,
        refused: &mut Refused,
    ) -> bool {
        let base = self.registry().snapshot(tenant);
        let index = base.superindex();
        let (kind, inputs) = match &compaction {
            Compaction::Merge(inputs) => ("merge", inputs.clone()),
            Compaction::Rewrite(segment) => ("rewrite", vec![segment.clone()]),
            Compaction::Full => ("full", index.segments().to_vec()),
        };
        // The selected segments may have been dropped or replaced since they were selected.
        if inputs
            .iter()
            .any(|i| !index.segments().iter().any(|s| Arc::ptr_eq(s, i)))
        {
            return true;
        }
        let segments_in = inputs.len();
        let shards_in = inputs.iter().map(|s| index.live_shards(s)).sum::<usize>();
        let started = std::time::Instant::now();
        let prepared = match ShardRegistry::prepare_compaction(
            &base,
            compaction,
            self.config.compaction_reserve(),
            std::thread::available_parallelism().map_or(1, usize::from),
        ) {
            Ok(prepared) => prepared,
            Err(error) if error.refused() => {
                tracing::info!(name: "corfedo_superindex_compaction_refused", %tenant, kind,
                    segments_in, shards_in, universe_in = index.ordinal_universe(),
                    segment_bytes_in = inputs.iter().map(|s| s.memory_charge_bytes()).sum::<u64>(),
                    error = %error, "superindex compaction refused; its inputs stay");
                if kind != "full" {
                    refused.insert(&inputs);
                }
                return false;
            }
            Err(error) => {
                tracing::debug!(%error, "superindex compaction admission deferred");
                return true;
            }
        };
        let fallback = prepared.fallback();
        let prepare_ms = started.elapsed().as_secs_f64() * 1000.0;
        // The node state lock orders the commit with reconciliation, which replaces the registry.
        let (committed, rebased) = {
            let _s = self.state.lock().expect("node state");
            let current = self.registry();
            let rebased = !Arc::ptr_eq(&current.snapshot(tenant), &base);
            (current.commit_compaction(tenant, prepared), rebased)
        };
        tracing::info!(
            name: "corfedo_superindex_compaction",
            %tenant,
            kind,
            fallback,
            segments_in,
            shards_in,
            universe_in = index.ordinal_universe(),
            segments_before = index.segment_count(),
            committed = matches!(committed, Ok(true)),
            rebased,
            prepare_ms,
            duration_ms = started.elapsed().as_secs_f64() * 1000.0,
            "superindex compaction"
        );
        match committed {
            Ok(true) => {
                self.changed();
                // A load waiting for memory may fit now.
                self.notify.notify_one();
            }
            Ok(false) => {}
            Err(error) => tracing::debug!(%error, "superindex compaction admission deferred"),
        }
        true
    }
}

/// The compactor's memory between passes.
#[derive(Default)]
struct Compactor {
    /// Each tenant's shard set signature (ordinal universe, live shards) and when it was first
    /// seen.
    seen: BTreeMap<TenantId, ((u32, usize), tokio::time::Instant)>,
    refused: BTreeMap<TenantId, Refused>,
    /// The signature at which a tenant's full compaction was refused.
    refused_full: BTreeMap<TenantId, (u32, usize)>,
}

/// Input sets of refused merges and rewrites. A set's segments stay allocated while it is held,
/// so a new segment cannot take the address of a refused one.
#[derive(Default)]
struct Refused(Vec<Vec<Weak<Segment>>>);
impl Refused {
    fn insert(&mut self, inputs: &[Arc<Segment>]) {
        self.0.push(inputs.iter().map(Arc::downgrade).collect());
    }

    fn contains(&self, inputs: &[Arc<Segment>]) -> bool {
        self.0.iter().any(|set| {
            set.len() == inputs.len()
                && set.iter().all(|w| {
                    inputs
                        .iter()
                        .any(|i| std::ptr::eq(w.as_ptr(), Arc::as_ptr(i)))
                })
        })
    }

    /// Forgets the sets whose segments are no longer all in `index`.
    fn retain(&mut self, index: &Superindex) {
        self.0.retain(|set| {
            set.iter().all(|w| {
                index
                    .segments()
                    .iter()
                    .any(|s| std::ptr::eq(w.as_ptr(), Arc::as_ptr(s)))
            })
        });
    }
}

/// A full compaction waits for this long without installs or removals in the tenant.
const QUIET_COMPACTION: Duration = Duration::from_secs(5);
/// Segments merge in tiers of this factor: a tier holds segments of up to `MERGE_FACTOR^k`
/// live shards.
const MERGE_FACTOR: usize = 8;
/// The smallest segments, whose keys take up to `cap` bytes merged, of the lowest tier that holds
/// `MERGE_FACTOR` of them, unless that set was refused.
fn tiered_merge(index: &Superindex, cap: u64, refused: &Refused) -> Option<Vec<Arc<Segment>>> {
    let mut tiers: BTreeMap<u32, Vec<Arc<Segment>>> = BTreeMap::new();
    for segment in index.segments() {
        let live = index.live_shards(segment).max(1);
        tiers
            .entry(live.ilog(MERGE_FACTOR))
            .or_default()
            .push(segment.clone());
    }
    tiers
        .into_values()
        .filter(|segments| segments.len() >= MERGE_FACTOR)
        .find_map(|mut segments| {
            segments.sort_by_key(|s| s.merge_bytes());
            let mut bytes = 0u64;
            let inputs: Vec<_> = segments
                .into_iter()
                .take_while(|s| {
                    bytes = bytes.saturating_add(s.merge_bytes());
                    bytes <= cap
                })
                .collect();
            (inputs.len() >= 2 && !refused.contains(&inputs)).then_some(inputs)
        })
}

#[cfg(test)]
#[path = "../../tests/unit/search_reclaim.rs"]
mod reclaim_tests;
