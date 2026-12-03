//! Superindex compaction: a background task that compacts each tenant's segments into as few as
//! the segment cap allows once its first loads end, merges new segments in tiers while its shards
//! change, merges the smallest segments up to the cap once its shard set is quiet, and rewrites
//! segments of removed shards when a load waits for memory. Commits are ordered with
//! reconciliation by the node state lock.
use super::{Node, permit_source};
use corfedo_model::*;
use corfedo_search::registry::{Committed, Compaction, ShardRegistry};
use corfedo_search::superindex::{Overlap, Segment, SegmentId, ShardSetId, Superindex, Workers};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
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
        let queued = self.compute.clone();
        Workers::with_permits(
            self.compaction_threads(),
            permit_source(&self.compute),
            Box::new(move || queued.activity().1 > 0),
        )
    }

    /// The overlap pool, of which a compaction may hold all, and the segment cap: half of it,
    /// so that any segment can be rewritten within the pool.
    fn overlap(&self) -> Overlap {
        Overlap::new(self.overlap.clone(), self.config.overlap_pool() / 2)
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

    /// A tenant's superindex is compacted into as few segments as the segment cap allows, half
    /// the overlap pool, so that any segment can be rewritten within the pool. While the tenant's
    /// first loads run nothing is merged; when they end its segments are merged at once. Later,
    /// while its shards are installed or removed, segments of similar size are merged, so a
    /// shard is rewritten a few times instead of with every compaction, and once its shard set
    /// has not changed for `QUIET_COMPACTION` the smallest segments are merged up to the cap and
    /// segments holding removed shards are rewritten. When a load waits for memory, the segments
    /// whose bytes exceed what their live shards declare are rewritten first, those that free
    /// the most first. Refused work is not selected again until its inputs change. A stopped
    /// compactor starts no more work.
    fn compact(&self, state: &mut Compactor) {
        let reclaim = self.reclaim.swap(false, Ordering::AcqRel);
        let (tenants, loading): (BTreeSet<_>, BTreeSet<_>) = {
            let s = self.state.lock().expect("node state");
            let serving = self.serving();
            if !serving.confirmed || serving.shutdown {
                return;
            }
            let tenants: BTreeSet<TenantId> = s
                .tasks
                .values()
                .flat_map(|t| t.references.iter().map(|a| a.content().tenant_id))
                .collect();
            let loading = tenants
                .iter()
                .copied()
                .filter(|t| s.first_loads.running(*t))
                .collect();
            (tenants, loading)
        };
        let now = tokio::time::Instant::now();
        state.seen.retain(|t, _| tenants.contains(t));
        state.refused.retain(|t, _| tenants.contains(t));
        state.loaded.retain(|t| tenants.contains(t));
        let overlap = self.overlap();
        let (pool, cap) = (overlap.limit(), overlap.cap());
        let threads = self.compaction_threads();
        for tenant in tenants {
            if state.stop.is_cancelled() {
                return;
            }
            let refused = state.refused.entry(tenant).or_default();
            // Work is selected from the current snapshot, so that it sees the compactions
            // committed before it.
            if reclaim {
                let index = self.registry().snapshot(tenant).superindex().clone();
                refused.retain(&index);
                let mut freed: Vec<_> = index
                    .segments()
                    .iter()
                    .map(|s| (index.overhang(s), s))
                    .filter(|(bytes, s)| *bytes > 0 && !refused.contains(std::slice::from_ref(*s)))
                    .collect();
                freed.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
                for (_, segment) in freed {
                    if state.stop.is_cancelled() {
                        return;
                    }
                    self.run_compaction(
                        &state.stop,
                        tenant,
                        Kind::Reclaim,
                        Compaction::Rewrite(segment.clone()),
                        refused,
                    );
                }
            }
            if loading.contains(&tenant) {
                state.loaded.remove(&tenant);
                continue;
            }
            let base = self.registry().snapshot(tenant);
            let index = base.superindex();
            refused.retain(index);
            let shards = index.shard_set();
            // The end of the first loads counts as a quiet shard set, also when they ended
            // between two passes.
            let since = if state.loaded.insert(tenant) {
                state.seen.insert(tenant, (shards, None));
                None
            } else {
                match state.seen.get(&tenant) {
                    Some((s, since)) if *s == shards => *since,
                    _ => {
                        state.seen.insert(tenant, (shards, Some(now)));
                        Some(now)
                    }
                }
            };
            let quiet = since.is_none_or(|since| now.duration_since(since) >= QUIET_COMPACTION);
            let fits = |inputs: &[Segment]| {
                inputs.iter().map(Segment::merge_bytes).sum::<u64>() <= cap
                    && index.merge_reservation_bytes(inputs, threads, pool) <= pool
            };
            let (kind, compaction) = if quiet {
                if let Some(inputs) = smallest(index, &fits, refused) {
                    (Kind::Full, Compaction::Merge(inputs))
                } else if let Some(segment) = most_removed(index, refused) {
                    (Kind::Rewrite, Compaction::Rewrite(segment))
                } else {
                    continue;
                }
            } else if let Some(inputs) = tiered_merge(index, &fits, refused) {
                (Kind::Merge, Compaction::Merge(inputs))
            } else {
                continue;
            };
            self.run_compaction(&state.stop, tenant, kind, compaction, refused);
        }
    }

    /// Prepares and commits one compaction of the tenant's current snapshot. Refused work is
    /// recorded in `refused`.
    fn run_compaction(
        &self,
        stop: &CancellationToken,
        tenant: TenantId,
        kind: Kind,
        compaction: Compaction,
        refused: &mut Refused,
    ) {
        if stop.is_cancelled() {
            return;
        }
        let base = self.registry().snapshot(tenant);
        let index = base.superindex();
        let selected = match &compaction {
            Compaction::Merge(inputs) => inputs.clone(),
            Compaction::Rewrite(segment) => vec![segment.clone()],
        };
        // The selected segments may have been dropped or replaced since they were selected, and
        // their shards renumbered.
        let Some(inputs) = index.resolve(&selected) else {
            return;
        };
        let segments_in = inputs.len();
        let shards_in = inputs.iter().map(|s| index.live_shards(s)).sum::<usize>();
        // The calling thread holds a compute permit. A reclaim frees memory a load waits for, so
        // it waits in line with requests until the compactor stops; other work runs only when a
        // permit is free.
        let permit = if kind == Kind::Reclaim {
            tokio::runtime::Handle::current().block_on(async {
                // A stop that comes with a free slot wins.
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => None,
                    permit = self.compute.acquire_slot() => permit,
                }
            })
        } else {
            self.compute.try_acquire_slot()
        };
        let Some(_permit) = permit else {
            return;
        };
        let started = std::time::Instant::now();
        let overlap = self.overlap();
        let prepared =
            match ShardRegistry::prepare_compaction(&base, compaction, &overlap, self.workers()) {
                Ok(Some(prepared)) => prepared,
                Ok(None) => return,
                Err(error) if error.refused() => {
                    tracing::info!(name: "corfedo_superindex_compaction_refused", %tenant,
                    kind = kind.name(), segments_in, shards_in,
                    universe_in = index.ordinal_universe(),
                    segment_bytes_in = inputs.iter().map(|s| s.memory_charge_bytes()).sum::<u64>(),
                    error = %error, "superindex compaction refused; its inputs stay");
                    refused.insert(index, &inputs);
                    return;
                }
                Err(error) => {
                    tracing::debug!(%error, "superindex compaction admission deferred");
                    return;
                }
            };
        let segments_out = prepared.outputs();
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
            segments_in,
            segments_out,
            shards_in,
            universe_in = index.ordinal_universe(),
            segments_before = index.segment_count(),
            committed = matches!(committed, Ok(Committed::Applied)),
            rebased,
            prepare_ms,
            duration_ms = started.elapsed().as_secs_f64() * 1000.0,
            "superindex compaction"
        );
        match committed {
            Ok(Committed::Applied) => {
                self.changed();
                // A load waiting for memory may fit now.
                self.notify.notify_one();
            }
            Ok(Committed::Stale) => {}
            Ok(Committed::Unfunded) => {
                tracing::info!(name: "corfedo_superindex_compaction_refused", %tenant,
                    kind = kind.name(), segments_in, shards_in,
                    error = "the compaction does not fund its new segments",
                    "superindex compaction refused; its inputs stay");
                refused.insert(index, &inputs);
            }
            Err(error) if error.refused() => {
                tracing::info!(name: "corfedo_superindex_compaction_refused", %tenant,
                    kind = kind.name(), segments_in, shards_in, error = %error,
                    "superindex compaction refused; its inputs stay");
                refused.insert(index, &inputs);
            }
            Err(error) => tracing::debug!(%error, "superindex compaction admission deferred"),
        }
    }
}

/// What a compaction does, for selection and telemetry.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A tier of segments merged while the tenant's shards change.
    Merge,
    /// The smallest segments merged up to the segment cap, once the shard set is quiet.
    Full,
    /// One segment rewritten without its removed shards, once the shard set is quiet.
    Rewrite,
    /// One segment rewritten without its removed shards for a load that waits for memory.
    Reclaim,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Full => "full",
            Self::Rewrite => "rewrite",
            Self::Reclaim => "reclaim",
        }
    }
}

/// The compactor's memory between passes.
#[derive(Default)]
struct Compactor {
    /// Stops the compactor, also while a rewrite waits for a compute permit.
    stop: CancellationToken,
    /// Each tenant's shard set and since when it is unchanged; none when it counts as quiet.
    seen: BTreeMap<TenantId, (ShardSetId, Option<tokio::time::Instant>)>,
    refused: BTreeMap<TenantId, Refused>,
    /// The tenants whose first loads the compactor has seen end.
    loaded: BTreeSet<TenantId>,
}

/// Input sets of refused merges and rewrites, each segment with its live shards in the snapshot
/// the work was prepared from. A set is forgotten once one of its segments is gone or has lost
/// shards, since the work may then fit.
#[derive(Default)]
struct Refused(Vec<BTreeMap<SegmentId, usize>>);
impl Refused {
    /// Records `inputs`, segments of `index`.
    fn insert(&mut self, index: &Superindex, inputs: &[Segment]) {
        self.0.push(live(index, inputs));
    }

    fn contains(&self, inputs: &[Segment]) -> bool {
        self.0.iter().any(|set| {
            set.len() == inputs.len() && inputs.iter().all(|s| set.contains_key(&s.id()))
        })
    }

    /// Forgets the sets whose segments are no longer all in `index` with the same live shards.
    fn retain(&mut self, index: &Superindex) {
        let current = live(index, index.segments());
        self.0
            .retain(|set| set.iter().all(|(id, n)| current.get(id) == Some(n)));
    }
}

/// The live shards of each of `segments`, segments of `index`.
fn live(index: &Superindex, segments: &[Segment]) -> BTreeMap<SegmentId, usize> {
    (segments.iter())
        .map(|s| (s.id(), index.live_shards(s)))
        .collect()
}

/// Merges of the smallest segments and rewrites wait for this long without installs or removals
/// in the tenant.
const QUIET_COMPACTION: Duration = Duration::from_secs(5);
/// Segments merge in tiers of this factor: a tier holds segments of up to `MERGE_FACTOR^k`
/// merged bytes ([`Segment::merge_bytes`]).
const MERGE_FACTOR: u64 = 8;

/// The longest prefix of `segments` that `fits` and was not refused, if it holds at least two
/// segments; a merge's reservation grows with its inputs.
fn prefix(
    mut segments: Vec<Segment>,
    fits: &impl Fn(&[Segment]) -> bool,
    refused: &Refused,
) -> Option<Vec<Segment>> {
    segments.sort_by_key(|s| s.merge_bytes());
    let (mut lo, mut hi) = (0, segments.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&segments[..mid]) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    while lo >= 2 && refused.contains(&segments[..lo]) {
        lo -= 1;
    }
    segments.truncate(lo);
    (segments.len() >= 2).then_some(segments)
}

/// The smallest segments of the lowest tier that holds `MERGE_FACTOR` of them, as many as
/// `fits`, unless that set was refused.
fn tiered_merge(
    index: &Superindex,
    fits: &impl Fn(&[Segment]) -> bool,
    refused: &Refused,
) -> Option<Vec<Segment>> {
    let mut tiers: BTreeMap<u32, Vec<Segment>> = BTreeMap::new();
    for segment in index.segments() {
        tiers
            .entry(segment.merge_bytes().max(1).ilog(MERGE_FACTOR))
            .or_default()
            .push(segment.clone());
    }
    tiers
        .into_values()
        .filter(|segments| segments.len() >= MERGE_FACTOR as usize)
        .find_map(|segments| prefix(segments, fits, refused))
}

/// The smallest segments of the tenant, as many as `fits`, unless that set was refused.
fn smallest(
    index: &Superindex,
    fits: &impl Fn(&[Segment]) -> bool,
    refused: &Refused,
) -> Option<Vec<Segment>> {
    prefix(index.segments().to_vec(), fits, refused)
}

/// The segment with the largest share of removed shards, unless its rewrite was refused.
fn most_removed(index: &Superindex, refused: &Refused) -> Option<Segment> {
    index
        .segments()
        .iter()
        .filter(|s| index.live_shards(s) < s.shard_ordinals().len())
        .filter(|s| !refused.contains(std::slice::from_ref(*s)))
        .max_by_key(|s| {
            let removed = s.shard_ordinals().len() - index.live_shards(s);
            (removed * 1024 / s.shard_ordinals().len(), removed)
        })
        .cloned()
}

#[cfg(test)]
#[path = "../../tests/unit/search_compaction.rs"]
mod compaction_tests;
