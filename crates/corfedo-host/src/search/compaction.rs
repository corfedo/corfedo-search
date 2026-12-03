//! Superindex compaction: a background task that merges a tenant's segments in tiers, merges them
//! all once the tenant's shard set is quiet, and rewrites segments of removed shards when a load
//! waits for memory. Commits are ordered with reconciliation by the node state lock.
use super::Node;
use corfedo_model::*;
use corfedo_search::registry::{Compaction, ShardRegistry};
use corfedo_search::superindex::{Ordinals, Overlap, Payload, Segment, Superindex, Workers};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak, atomic::Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

impl Node {
    /// The threads a compaction runs on: every compute slot until the node first reports it
    /// is loaded, then half of them, at most one per core.
    fn compaction_threads(&self) -> usize {
        let slots = self.config.compute_slots;
        let slots = if self.readiness.loaded() {
            (slots / 2).max(1)
        } else {
            slots
        };
        slots.min(std::thread::available_parallelism().map_or(1, usize::from))
    }

    /// A compaction's workers: the calling thread, which holds a compute permit, and extra
    /// workers with permits taken without waiting, which they return between key ranges while
    /// requests wait for a slot.
    fn workers(&self) -> Workers {
        let (permits, queued) = (self.compute.clone(), self.compute.clone());
        Workers::with_permits(
            self.compaction_threads(),
            Box::new(move || {
                permits
                    .try_acquire_slot()
                    .map(|permit| Box::new(permit) as Box<dyn Send>)
            }),
            Box::new(move || queued.activity().1 > 0),
        )
    }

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
        let mut state = Compactor {
            stop: stop.clone(),
            ..Compactor::default()
        };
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
    /// compaction merges every segment into one without the removed shards; it waits until the
    /// tenant's shard set has not changed for `QUIET_COMPACTION`, and runs only for a tenant
    /// whose merge fits the overlap pool. When a load waits for memory, every segment that
    /// holds removed shards is rewritten first. Refused work is not selected again until its
    /// inputs change.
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
            // Work is selected from the current snapshot, so that it sees the compactions
            // committed before it.
            if reclaim {
                let index = self.registry().snapshot(tenant).superindex().clone();
                for segment in index.segments() {
                    if index.live_shards(segment) < segment.shard_ordinals().len()
                        && !refused.contains(std::slice::from_ref(segment))
                    {
                        self.run_compaction(
                            &state.stop,
                            tenant,
                            Kind::Rewrite,
                            Compaction::Rewrite(segment.clone()),
                            refused,
                        );
                    }
                }
            }
            let base = self.registry().snapshot(tenant);
            let index = base.superindex();
            refused.retain(index);
            let shards = Arc::downgrade(index.ordinal_table());
            let since = match state.seen.get(&tenant) {
                Some((s, at)) if s.ptr_eq(&shards) => *at,
                _ => {
                    state.seen.insert(tenant, (shards.clone(), now));
                    now
                }
            };
            let cap = self.config.overlap_pool();
            let threads = self.compaction_threads();
            let removed = index
                .segments()
                .iter()
                .any(|s| index.live_shards(s) < s.shard_ordinals().len());
            let (kind, inputs) = if let Some(inputs) = tiered_merge(index, threads, cap, refused) {
                (Kind::Merge, inputs)
            } else if (index.segment_count() > 1 || removed)
                && now.duration_since(since) >= QUIET_COMPACTION
                && index.merge_reservation_bytes(index.segments(), threads, cap) <= cap
                && !state
                    .refused_full
                    .get(&tenant)
                    .is_some_and(|s| s.ptr_eq(&shards))
            {
                (Kind::Full, index.segments().to_vec())
            } else {
                continue;
            };
            if !self.run_compaction(
                &state.stop,
                tenant,
                kind,
                Compaction::Merge(inputs),
                refused,
            ) && kind == Kind::Full
            {
                state.refused_full.insert(tenant, shards);
            }
        }
    }

    /// Prepares and commits one compaction of the tenant's current snapshot. Returns false when
    /// the compaction was refused; refused merges and rewrites are also recorded in `refused`.
    fn run_compaction(
        &self,
        stop: &CancellationToken,
        tenant: TenantId,
        kind: Kind,
        compaction: Compaction,
        refused: &mut Refused,
    ) -> bool {
        let base = self.registry().snapshot(tenant);
        let index = base.superindex();
        let selected = match &compaction {
            Compaction::Merge(inputs) => inputs.clone(),
            Compaction::Rewrite(segment) => vec![segment.clone()],
        };
        // The selected segments may have been dropped or replaced since they were selected, and
        // their shards renumbered.
        let Some(inputs) = index.resolve(&selected) else {
            return true;
        };
        let segments_in = inputs.len();
        let shards_in = inputs.iter().map(|s| index.live_shards(s)).sum::<usize>();
        // The calling thread holds a compute permit. A rewrite reclaims memory a load waits for,
        // so it waits in line with requests until the compactor stops; other work runs only when
        // a permit is free.
        let permit = if kind == Kind::Rewrite {
            tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    permit = self.compute.acquire_slot() => permit,
                    _ = stop.cancelled() => None,
                }
            })
        } else {
            self.compute.try_acquire_slot()
        };
        let Some(_permit) = permit else {
            return true;
        };
        let started = std::time::Instant::now();
        let overlap = Overlap {
            budget: Some(self.overlap.clone()),
            limit: self.config.overlap_pool(),
        };
        let prepared =
            match ShardRegistry::prepare_compaction(&base, compaction, &overlap, self.workers()) {
                Ok(Some(prepared)) => prepared,
                Ok(None) => return true,
                Err(error) if error.refused() => {
                    tracing::info!(name: "corfedo_superindex_compaction_refused", %tenant,
                    kind = kind.name(), segments_in, shards_in,
                    universe_in = index.ordinal_universe(),
                    segment_bytes_in = inputs.iter().map(|s| s.memory_charge_bytes()).sum::<u64>(),
                    error = %error, "superindex compaction refused; its inputs stay");
                    if kind != Kind::Full {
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
        // The node state lock orders the commit with reconciliation and installs.
        let (committed, rebased) = {
            let _s = self.state.lock().expect("node state");
            let current = self.registry();
            let rebased = !Arc::ptr_eq(&current.snapshot(tenant), &base);
            (current.commit_compaction(tenant, prepared), rebased)
        };
        tracing::info!(
            name: "corfedo_superindex_compaction",
            %tenant,
            kind = kind.name(),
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

/// What a compaction does, for selection and telemetry.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A tier of segments merged.
    Merge,
    /// Every segment merged into one.
    Full,
    /// One segment rewritten without its removed shards.
    Rewrite,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Full => "full",
            Self::Rewrite => "rewrite",
        }
    }
}

/// The compactor's memory between passes. A tenant's shard set is identified by its ordinal
/// table ([`Superindex::ordinal_table`]); a held `Weak` keeps the table's allocation, so a new
/// table cannot take its address.
#[derive(Default)]
struct Compactor {
    /// Stops the compactor, also while a rewrite waits for a compute permit.
    stop: CancellationToken,
    /// Each tenant's shard set and when it was first seen.
    seen: BTreeMap<TenantId, (Weak<Ordinals>, tokio::time::Instant)>,
    refused: BTreeMap<TenantId, Refused>,
    /// The shard set at which a tenant's full compaction was refused.
    refused_full: BTreeMap<TenantId, Weak<Ordinals>>,
}

/// Input sets of refused merges and rewrites, by payload. A set's payloads stay allocated while
/// it is held, so a new payload cannot take the address of a refused one.
#[derive(Default)]
struct Refused(Vec<Vec<Weak<Payload>>>);
impl Refused {
    fn insert(&mut self, inputs: &[Segment]) {
        self.0
            .push(inputs.iter().map(|s| Arc::downgrade(s.payload())).collect());
    }

    fn contains(&self, inputs: &[Segment]) -> bool {
        self.0.iter().any(|set| {
            set.len() == inputs.len()
                && set.iter().all(|w| {
                    inputs
                        .iter()
                        .any(|i| std::ptr::eq(w.as_ptr(), Arc::as_ptr(i.payload())))
                })
        })
    }

    /// Forgets the sets whose payloads are no longer all in `index`.
    fn retain(&mut self, index: &Superindex) {
        self.0.retain(|set| {
            set.iter().all(|w| {
                index
                    .segments()
                    .iter()
                    .any(|s| std::ptr::eq(w.as_ptr(), Arc::as_ptr(s.payload())))
            })
        });
    }
}

/// A full compaction waits for this long without installs or removals in the tenant.
const QUIET_COMPACTION: Duration = Duration::from_secs(5);
/// Segments merge in tiers of this factor: a tier holds segments of up to `MERGE_FACTOR^k`
/// live shards.
const MERGE_FACTOR: usize = 8;
/// The smallest segments of the lowest tier that holds `MERGE_FACTOR` of them, as many as a
/// merge of them reserves at most `cap` bytes for, unless that set was refused.
fn tiered_merge(
    index: &Superindex,
    threads: usize,
    cap: u64,
    refused: &Refused,
) -> Option<Vec<Segment>> {
    let mut tiers: BTreeMap<u32, Vec<Segment>> = BTreeMap::new();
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
            // The longest prefix that fits; a merge's reservation grows with its inputs.
            let fits =
                |n: usize| index.merge_reservation_bytes(&segments[..n], threads, cap) <= cap;
            let (mut lo, mut hi) = (0, segments.len());
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if fits(mid) {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            segments.truncate(lo);
            (segments.len() >= 2 && !refused.contains(&segments)).then_some(segments)
        })
}

#[cfg(test)]
#[path = "../../tests/unit/search_reclaim.rs"]
mod reclaim_tests;
