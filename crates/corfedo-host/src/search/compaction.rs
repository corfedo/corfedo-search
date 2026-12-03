//! Background compaction of each tenant's superindex and module index: once its first loads end,
//! each is compacted into as few segments as the segment cap allows; while its shards change,
//! new segments merge in tiers and a segment of which a quarter is removed is rewritten; once its
//! shard set is quiet, the smallest segments merge up to the cap and segments of removed shards
//! or builds are rewritten; and when a load waits for memory, segments of removed shards and
//! builds are rewritten. A compaction stops when the compactor stops and, unless it reclaims
//! memory, when a load waits for memory. Both indexes follow one policy
//! and draw on one overlap pool. Commits are ordered with reconciliation by the node state lock.
use super::{Node, permit_source};
use corfedo_compaction::{Overlap, Workers};
use corfedo_discovery::{
    Segment as ModuleSegment, SegmentId as ModuleSegmentId, index::DiscoverySnapshot,
};
use corfedo_model::*;
use corfedo_search::registry::{Committed, Compaction, ShardRegistry};
use corfedo_search::superindex::{Segment, SegmentId, Superindex};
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
    /// requests wait for a slot. The compaction stops when the compactor stops, and, unless it
    /// is a reclaim, when a load waits for memory, so that the reclaim runs next.
    fn workers(&self, stop: &CancellationToken, kind: Kind) -> Workers {
        let queued = self.compute.clone();
        let (stop, reclaim) = (stop.clone(), self.reclaim.clone());
        Workers::with_permits(
            self.compaction_threads(),
            permit_source(&self.compute),
            Box::new(move || queued.activity().1 > 0),
        )
        .until(move || {
            stop.is_cancelled() || (kind != Kind::Reclaim && reclaim.load(Ordering::Acquire))
        })
    }

    /// The overlap pool, of which a compaction may hold all, and the segment cap: half of it,
    /// so that any segment can be rewritten within the pool.
    fn overlap(&self) -> Overlap {
        Overlap::new(self.overlap.clone(), self.config.overlap_pool() / 2)
    }

    /// The tenant's module index, none for a tenant without search placements.
    fn module_index_of(&self, tenant: TenantId) -> Option<DiscoverySnapshot> {
        let s = self.state.lock().expect("node state");
        s.modules.get(&tenant).map(|m| m.index.clone())
    }

    /// The compute permit a compaction's calling thread holds. A reclaim frees memory a load
    /// waits for, so it waits in line with requests until the compactor stops; other work runs
    /// only when a permit is free.
    fn compaction_permit(
        &self,
        stop: &CancellationToken,
        kind: Kind,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        if kind == Kind::Reclaim {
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
        }
    }

    /// The current serving view's shard registry.
    fn registry(&self) -> Arc<ShardRegistry> {
        self.serving().search.registry().clone()
    }

    /// Index maintenance, off the load path: loads keep starting and finishing while a
    /// compaction runs, and its result is rebased onto shards installed or removed meanwhile.
    /// A load that waits for memory wakes it to reclaim the segments of removed shards and
    /// builds.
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
                        "index compaction stopped");
                    break;
                }
            }
        }
    }

    /// A tenant's superindex and module index are each compacted into as few segments as the
    /// segment cap allows, half the overlap pool, so that any segment can be rewritten within
    /// the pool. While the tenant's first loads run nothing is merged; when they end its
    /// segments are merged at once. Later, while its shards are installed or removed, segments
    /// of similar size are merged, so a shard or build is rewritten a few times instead of with
    /// every compaction, or else a segment of which a quarter is removed is rewritten, and once the index's shard or build set has not changed for
    /// `QUIET_COMPACTION` the smallest segments are merged up to the cap and segments holding
    /// removed shards or builds are rewritten. When a load waits for memory, the segments whose
    /// bytes exceed what their live shards or builds declare are rewritten first, those that
    /// free the most first: the superindex's, and the module index's only when the superindex's
    /// freed nothing, since superindex segments are the larger and a load that still waits
    /// wakes the compactor again. Refused work is not selected again until its inputs change.
    /// A stopped compactor starts no more work.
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
        state.module_seen.retain(|t, _| tenants.contains(t));
        state.module_refused.retain(|t, _| tenants.contains(t));
        state.loaded.retain(|t| tenants.contains(t));
        let overlap = self.overlap();
        let (pool, cap) = (overlap.limit(), overlap.cap());
        let threads = self.compaction_threads();
        for tenant in tenants {
            if state.stop.is_cancelled() {
                return;
            }
            let refused = state.refused.entry(tenant).or_default();
            let module_refused = state.module_refused.entry(tenant).or_default();
            // Work is selected from the current snapshot, so that it sees the compactions
            // committed before it.
            if reclaim {
                self.reclaim_segments(&state.stop, tenant, refused, module_refused);
                if state.stop.is_cancelled() {
                    return;
                }
            }
            if loading.contains(&tenant) {
                state.loaded.remove(&tenant);
                continue;
            }
            // The end of the first loads counts as a quiet set, also when they ended between
            // two passes.
            let first = state.loaded.insert(tenant);
            let base = self.registry().snapshot(tenant);
            let index = base.superindex();
            refused.retain(index);
            let is_quiet = quiet(&mut state.seen, tenant, index.shard_set(), first, now);
            let fits = |inputs: &[Segment]| {
                inputs.iter().map(Segment::merge_bytes).sum::<u64>() <= cap
                    && index.merge_reservation_bytes(inputs, threads, pool) <= pool
            };
            if let Some((kind, work)) = select(index, is_quiet, &fits, refused) {
                let compaction = match work {
                    Work::Merge(inputs) => Compaction::Merge(inputs),
                    Work::Rewrite(segment) => Compaction::Rewrite(segment),
                };
                self.run_compaction(&state.stop, tenant, kind, compaction, refused);
            }
            if state.stop.is_cancelled() {
                return;
            }
            let Some(index) = self.module_index_of(tenant) else {
                continue;
            };
            module_refused.retain(&index);
            let is_quiet = quiet(
                &mut state.module_seen,
                tenant,
                index.build_set(),
                first,
                now,
            );
            let fits = |inputs: &[ModuleSegment]| {
                inputs.iter().map(|s| index.merge_bytes(s)).sum::<u64>() <= cap
                    && index.merge_reservation_bytes(inputs, threads, pool) <= pool
            };
            let selected = select(&index, is_quiet, &fits, module_refused);
            drop(index);
            if let Some((kind, work)) = selected {
                let inputs = match work {
                    Work::Merge(inputs) => inputs,
                    Work::Rewrite(segment) => vec![segment],
                };
                self.run_module_compaction(&state.stop, tenant, kind, inputs, module_refused);
            }
        }
    }

    /// Rewrites the tenant's segments whose bytes exceed what their live shards or builds
    /// declare, for a load that waits for memory, those that free the most first: the
    /// superindex's, then the module index's only when the superindex's freed nothing.
    fn reclaim_segments(
        &self,
        stop: &CancellationToken,
        tenant: TenantId,
        refused: &mut Refused<Superindex>,
        module_refused: &mut Refused<DiscoverySnapshot>,
    ) {
        let index = self.registry().snapshot(tenant).superindex().clone();
        refused.retain(&index);
        let mut freed = false;
        for segment in reclaimable(&index, refused) {
            if stop.is_cancelled() {
                return;
            }
            freed |= self.run_compaction(
                stop,
                tenant,
                Kind::Reclaim,
                Compaction::Rewrite(segment),
                refused,
            );
        }
        if freed {
            return;
        }
        let Some(index) = self.module_index_of(tenant) else {
            return;
        };
        module_refused.retain(&index);
        let segments = reclaimable(&index, module_refused);
        // A rewrite that waits for a compute permit holds no index.
        drop(index);
        for segment in segments {
            if stop.is_cancelled() {
                return;
            }
            self.run_module_compaction(stop, tenant, Kind::Reclaim, vec![segment], module_refused);
        }
    }

    /// Prepares and commits one compaction of the tenant's current snapshot; returns whether
    /// it was committed. Refused work is recorded in `refused`.
    fn run_compaction(
        &self,
        stop: &CancellationToken,
        tenant: TenantId,
        kind: Kind,
        compaction: Compaction,
        refused: &mut Refused<Superindex>,
    ) -> bool {
        if stop.is_cancelled() {
            return false;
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
            return false;
        };
        let segments_in = inputs.len();
        let shards_in = inputs.iter().map(|s| index.live_shards(s)).sum::<usize>();
        let Some(_permit) = self.compaction_permit(stop, kind) else {
            return false;
        };
        let started = std::time::Instant::now();
        let overlap = self.overlap();
        let prepared = match ShardRegistry::prepare_compaction(
            &base,
            compaction,
            &overlap,
            self.workers(stop, kind),
        ) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return false,
            Err(error) if error.refused() => {
                tracing::info!(name: "corfedo_superindex_compaction_refused", %tenant,
                    kind = kind.name(), segments_in, shards_in,
                    universe_in = index.ordinal_universe(),
                    segment_bytes_in = inputs.iter().map(|s| s.memory_charge_bytes()).sum::<u64>(),
                    error = %error, "superindex compaction refused; its inputs stay");
                refused.insert(index, &inputs);
                return false;
            }
            Err(error) => {
                tracing::debug!(%error, "superindex compaction admission deferred");
                return false;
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
                return true;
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
        false
    }

    /// Merges `inputs`, segments of the tenant's module index, into one segment on the calling
    /// thread, which holds a compute permit, and the compaction's extra workers, and commits it;
    /// a rewrite is a merge of one segment.
    /// Refused work is recorded in `refused`.
    fn run_module_compaction(
        &self,
        stop: &CancellationToken,
        tenant: TenantId,
        kind: Kind,
        inputs: Vec<ModuleSegment>,
        refused: &mut Refused<DiscoverySnapshot>,
    ) {
        if stop.is_cancelled() {
            return;
        }
        // The index is taken once the permit is held, so that a compaction waiting for one holds
        // no builds that are withdrawn meanwhile.
        let Some(_permit) = self.compaction_permit(stop, kind) else {
            return;
        };
        let Some(index) = self.module_index_of(tenant) else {
            return;
        };
        // The selected segments may have been dropped or replaced since they were selected.
        let Some(inputs) = index.resolve(&inputs) else {
            return;
        };
        let segments_in = inputs.len();
        let builds_in = inputs.iter().map(|s| index.live_builds(s)).sum::<usize>();
        let started = std::time::Instant::now();
        let refuse = |refused: &mut Refused<DiscoverySnapshot>, error: &dyn std::fmt::Display| {
            tracing::info!(name: "corfedo_module_compaction_refused", %tenant,
                kind = kind.name(), segments_in, builds_in,
                segment_bytes_in = inputs.iter().map(|s| s.memory_charge_bytes()).sum::<u64>(),
                error = %error, "module index compaction refused; its inputs stay");
            refused.insert(&index, &inputs);
        };
        let outputs = match index.merge(&inputs, &self.overlap(), self.workers(stop, kind)) {
            Ok(merged) => merged.into_iter().collect(),
            Err(error) if error.refused() => return refuse(refused, &error),
            Err(error) => {
                tracing::debug!(%error, "module index compaction admission deferred");
                return;
            }
        };
        let prepare_ms = started.elapsed().as_secs_f64() * 1000.0;
        // The node state lock orders the commit with reconciliation and installs.
        let committed = {
            let mut s = self.state.lock().expect("node state");
            let Some(m) = s.modules.get_mut(&tenant) else {
                return;
            };
            let rebased = m.index.build_set() != index.build_set();
            match m.index.replacement(&inputs, outputs, m.slack.as_ref()) {
                Ok(replacement) => {
                    let (next, slack) = replacement.fund(m.slack.take());
                    m.index = next;
                    m.slack = slack;
                    m.settle();
                    let segments_after = m.index.segment_count();
                    self.publish_modules(&mut s);
                    Ok((rebased, segments_after))
                }
                Err(refusal) => Err(refusal),
            }
        };
        match committed {
            Ok((rebased, segments_after)) => {
                tracing::info!(
                    name: "corfedo_module_compaction",
                    %tenant,
                    kind = kind.name(),
                    segments_in,
                    builds_in,
                    segments_before = index.segment_count(),
                    segments_after,
                    rebased,
                    prepare_ms,
                    duration_ms = started.elapsed().as_secs_f64() * 1000.0,
                    "module index compaction"
                );
                self.changed();
                // A load waiting for memory may fit now.
                self.notify.notify_one();
            }
            Err(corfedo_discovery::Refusal::Stale) => {}
            Err(corfedo_discovery::Refusal::Unfunded) => {
                refuse(refused, &"the compaction does not fund its new segment")
            }
            Err(corfedo_discovery::Refusal::Unaccounted) => {
                refuse(refused, &MemoryError::Unaccounted)
            }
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
    seen: BTreeMap<
        TenantId,
        (
            corfedo_search::superindex::ShardSetId,
            Option<tokio::time::Instant>,
        ),
    >,
    refused: BTreeMap<TenantId, Refused<Superindex>>,
    /// Each tenant's module index build set and since when it is unchanged; none when it counts
    /// as quiet.
    module_seen: BTreeMap<
        TenantId,
        (
            corfedo_discovery::index::BuildSetId,
            Option<tokio::time::Instant>,
        ),
    >,
    module_refused: BTreeMap<TenantId, Refused<DiscoverySnapshot>>,
    /// The tenants whose first loads the compactor has seen end.
    loaded: BTreeSet<TenantId>,
}

/// Whether the tenant's set `set` has not changed for `QUIET_COMPACTION`, recording when it
/// changed in `seen`. At the end of the tenant's first loads (`first`) it counts as quiet.
fn quiet<S: PartialEq + Copy>(
    seen: &mut BTreeMap<TenantId, (S, Option<tokio::time::Instant>)>,
    tenant: TenantId,
    set: S,
    first: bool,
    now: tokio::time::Instant,
) -> bool {
    let since = if first {
        seen.insert(tenant, (set, None));
        None
    } else {
        match seen.get(&tenant) {
            Some((s, since)) if *s == set => *since,
            _ => {
                seen.insert(tenant, (set, Some(now)));
                Some(now)
            }
        }
    };
    since.is_none_or(|since| now.duration_since(since) >= QUIET_COMPACTION)
}

/// A tenant's index of segments as the compaction policy reads it: its superindex, of shards,
/// or its module index, of builds.
trait Segmented {
    type Segment: Clone;
    type Id: Ord + Copy;
    fn segments(&self) -> &[Self::Segment];
    fn id(segment: &Self::Segment) -> Self::Id;
    /// What the segment's live shards or builds take in a segment they are merged into.
    fn merge_bytes(&self, segment: &Self::Segment) -> u64;
    /// The segment's live shards or builds.
    fn live(&self, segment: &Self::Segment) -> usize;
    /// The shards or builds the segment holds, live or not.
    fn held(&self, segment: &Self::Segment) -> usize;
    /// The segment's bytes beyond what its live shards or builds declare.
    fn overhang(&self, segment: &Self::Segment) -> u64;
}

impl Segmented for Superindex {
    type Segment = Segment;
    type Id = SegmentId;

    fn segments(&self) -> &[Segment] {
        Superindex::segments(self)
    }

    fn id(segment: &Segment) -> SegmentId {
        segment.id()
    }

    fn merge_bytes(&self, segment: &Segment) -> u64 {
        segment.merge_bytes()
    }

    fn live(&self, segment: &Segment) -> usize {
        self.live_shards(segment)
    }

    fn held(&self, segment: &Segment) -> usize {
        segment.shard_ordinals().len()
    }

    fn overhang(&self, segment: &Segment) -> u64 {
        Superindex::overhang(self, segment)
    }
}

impl Segmented for DiscoverySnapshot {
    type Segment = ModuleSegment;
    type Id = ModuleSegmentId;

    fn segments(&self) -> &[ModuleSegment] {
        DiscoverySnapshot::segments(self)
    }

    fn id(segment: &ModuleSegment) -> ModuleSegmentId {
        segment.id()
    }

    fn merge_bytes(&self, segment: &ModuleSegment) -> u64 {
        DiscoverySnapshot::merge_bytes(self, segment)
    }

    fn live(&self, segment: &ModuleSegment) -> usize {
        self.live_builds(segment)
    }

    fn held(&self, segment: &ModuleSegment) -> usize {
        self.segment_builds(segment)
    }

    fn overhang(&self, segment: &ModuleSegment) -> u64 {
        DiscoverySnapshot::overhang(self, segment)
    }
}

/// Input sets of refused merges and rewrites, each segment with its live shards or builds in
/// the index the work was prepared from. A set is forgotten once one of its segments is gone or
/// has lost shards or builds, since the work may then fit.
struct Refused<I: Segmented>(Vec<BTreeMap<I::Id, usize>>);

impl<I: Segmented> Default for Refused<I> {
    fn default() -> Self {
        Self(vec![])
    }
}

impl<I: Segmented> Refused<I> {
    /// Records `inputs`, segments of `index`.
    fn insert(&mut self, index: &I, inputs: &[I::Segment]) {
        self.0.push(live(index, inputs));
    }

    fn contains(&self, inputs: &[I::Segment]) -> bool {
        self.0.iter().any(|set| {
            set.len() == inputs.len() && inputs.iter().all(|s| set.contains_key(&I::id(s)))
        })
    }

    /// Forgets the sets whose segments are no longer all in `index` with the same live shards
    /// or builds.
    fn retain(&mut self, index: &I) {
        let current = live(index, index.segments());
        self.0
            .retain(|set| set.iter().all(|(id, n)| current.get(id) == Some(n)));
    }
}

/// The live shards or builds of each of `segments`, segments of `index`.
fn live<I: Segmented>(index: &I, segments: &[I::Segment]) -> BTreeMap<I::Id, usize> {
    (segments.iter())
        .map(|s| (I::id(s), index.live(s)))
        .collect()
}

/// Merges of the smallest segments and rewrites wait for this long without installs or removals
/// in the tenant.
const QUIET_COMPACTION: Duration = Duration::from_secs(5);
/// The share of a segment's shards or builds, as a fraction, removed from which the segment is
/// rewritten also while the tenant's set changes.
const REWRITE_REMOVED: (u64, u64) = (1, 4);
/// Segments merge in tiers of this factor: a tier holds segments of up to `MERGE_FACTOR^k`
/// merged bytes ([`Segmented::merge_bytes`]).
const MERGE_FACTOR: u64 = 8;

/// What the policy does to an index.
enum Work<S> {
    Merge(Vec<S>),
    Rewrite(S),
}

/// The work the policy selects in `index`: once its set is `quiet`, a merge of the smallest
/// segments or else a rewrite of the segment with the most removed shards or builds; before, a
/// tiered merge or else a rewrite of a segment of which at least [`REWRITE_REMOVED`] is removed,
/// so that a tenant whose shards keep changing does not keep removed ones indefinitely.
fn select<I: Segmented>(
    index: &I,
    quiet: bool,
    fits: &impl Fn(&[I::Segment]) -> bool,
    refused: &Refused<I>,
) -> Option<(Kind, Work<I::Segment>)> {
    if !quiet {
        if let Some(inputs) = tiered_merge(index, fits, refused) {
            return Some((Kind::Merge, Work::Merge(inputs)));
        }
        return most_removed(index, refused)
            .filter(|s| {
                let (removed, held) =
                    ((index.held(s) - index.live(s)) as u64, index.held(s) as u64);
                removed * REWRITE_REMOVED.1 >= held * REWRITE_REMOVED.0
            })
            .map(|segment| (Kind::Rewrite, Work::Rewrite(segment)));
    }
    if let Some(inputs) = smallest(index, fits, refused) {
        return Some((Kind::Full, Work::Merge(inputs)));
    }
    most_removed(index, refused).map(|segment| (Kind::Rewrite, Work::Rewrite(segment)))
}

/// The longest prefix of `segments` that `fits` and was not refused, if it holds at least two
/// segments; a merge's reservation grows with its inputs.
fn prefix<I: Segmented>(
    index: &I,
    mut segments: Vec<I::Segment>,
    fits: &impl Fn(&[I::Segment]) -> bool,
    refused: &Refused<I>,
) -> Option<Vec<I::Segment>> {
    segments.sort_by_key(|s| index.merge_bytes(s));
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
fn tiered_merge<I: Segmented>(
    index: &I,
    fits: &impl Fn(&[I::Segment]) -> bool,
    refused: &Refused<I>,
) -> Option<Vec<I::Segment>> {
    let mut tiers: BTreeMap<u32, Vec<I::Segment>> = BTreeMap::new();
    for segment in index.segments() {
        tiers
            .entry(index.merge_bytes(segment).max(1).ilog(MERGE_FACTOR))
            .or_default()
            .push(segment.clone());
    }
    tiers
        .into_values()
        .filter(|segments| segments.len() >= MERGE_FACTOR as usize)
        .find_map(|segments| prefix(index, segments, fits, refused))
}

/// The smallest segments of the tenant, as many as `fits`, unless that set was refused.
fn smallest<I: Segmented>(
    index: &I,
    fits: &impl Fn(&[I::Segment]) -> bool,
    refused: &Refused<I>,
) -> Option<Vec<I::Segment>> {
    prefix(index, index.segments().to_vec(), fits, refused)
}

/// The segment with the largest share of removed shards or builds, unless its rewrite was
/// refused.
fn most_removed<I: Segmented>(index: &I, refused: &Refused<I>) -> Option<I::Segment> {
    index
        .segments()
        .iter()
        .filter(|s| index.live(s) < index.held(s))
        .filter(|s| !refused.contains(std::slice::from_ref(*s)))
        .max_by_key(|s| {
            let removed = index.held(s) - index.live(s);
            (removed * 1024 / index.held(s), removed)
        })
        .cloned()
}

/// The segments whose bytes exceed what their live shards or builds declare, unless their
/// rewrite was refused, those that free the most first.
fn reclaimable<I: Segmented>(index: &I, refused: &Refused<I>) -> Vec<I::Segment> {
    let mut freed: Vec<_> = index
        .segments()
        .iter()
        .map(|s| (index.overhang(s), s))
        .filter(|(bytes, s)| *bytes > 0 && !refused.contains(std::slice::from_ref(*s)))
        .collect();
    freed.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
    freed.into_iter().map(|(_, s)| s.clone()).collect()
}

#[cfg(test)]
#[path = "../../tests/unit/search_compaction.rs"]
mod compaction_tests;
