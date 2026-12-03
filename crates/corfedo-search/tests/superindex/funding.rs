//! Superindex funding: loads charge each shard's declared bytes in managed memory, the registry
//! keeps the declared superindex share beyond the segments' bytes as the tenant's slack, and
//! compactions run in a separate overlap pool and leave the replaced segments there.
use crate::common::*;
use corfedo_model::*;
use corfedo_search::registry::{
    Committed, Compaction, InstallToken, Placement, PreparedShard, RegistryError, SearchSnapshot,
    ShardRegistry,
};
use corfedo_search::superindex::{CompactionError, Overlap, Segment, Superindex};
use std::sync::Arc;

/// A tenant's registry whose loads are charged to `managed` and whose compactions run in `pool`.
struct Node {
    registry: ShardRegistry,
    managed: MemoryBudget,
    pool: MemoryBudget,
    shards: Vec<(ArtifactReference, Vec<corfedo_shard::FileInput>)>,
    revision: std::cell::Cell<u64>,
}

impl Node {
    /// `count` shards of one partition each, with the files `files(i)`.
    fn new(count: usize, files: impl Fn(usize) -> Vec<corfedo_shard::FileInput>) -> Self {
        let shards = (0..count)
            .map(|i| {
                let f = fixture(identity(i as u64 + 1, i as u128), 0, 1, files(i));
                (f.reference, files(i))
            })
            .collect();
        Self {
            registry: ShardRegistry::new(),
            managed: MemoryBudget::new(256 * 1024 * 1024),
            pool: MemoryBudget::new(64 * 1024 * 1024),
            shards,
            revision: std::cell::Cell::new(0),
        }
    }

    fn placements(&self, keep: &[usize]) -> Vec<Placement> {
        keep.iter()
            .map(|&i| Placement {
                artifact: self.shards[i].0.clone(),
                assignment_revision: AssignmentRevision::new(1).unwrap(),
            })
            .collect()
    }

    fn next_revision(&self) -> PlacementSnapshotRevision {
        self.revision.set(self.revision.get() + 1);
        PlacementSnapshotRevision::new(self.revision.get()).unwrap()
    }

    /// Sets the desired set to the shards `keep`.
    fn place(&self, keep: &[usize]) -> Vec<InstallToken> {
        self.registry
            .set_desired(tenant(), self.next_revision(), self.placements(keep))
            .unwrap()
    }

    /// A load of shard `i`: its own reader, charged its declared bytes.
    fn prepare(&self, i: usize) -> PreparedShard {
        let (reference, files) = &self.shards[i];
        let input = fixture_with_id(
            reference.content().clone(),
            0,
            1,
            files.clone(),
            reference.id(),
        );
        let charge = self
            .managed
            .reserve(reference.resident_bytes(), MemoryClass::Loading)
            .unwrap();
        PreparedShard::with_memory_charge(Arc::try_unwrap(input.reader).ok().unwrap(), charge)
            .unwrap()
    }

    /// Places and loads the shards `keep`, publishing the loads in one batch in that order, so
    /// they take ascending ordinals.
    fn load(&self, keep: &[usize]) {
        let tokens = self.place(keep);
        let batch: Vec<_> = keep
            .iter()
            .map(|&i| {
                let id = self.shards[i].0.id();
                let token = tokens.iter().find(|t| t.artifact.id() == id).unwrap();
                (token.clone(), self.prepare(i))
            })
            .collect();
        let results = self.registry.install_batch(tenant(), batch);
        assert!(results.into_iter().all(|r| r.is_ok()));
    }

    fn snapshot(&self) -> Arc<SearchSnapshot> {
        self.registry.snapshot(tenant())
    }

    fn overlap(&self) -> Overlap {
        Overlap::new(self.pool.clone(), u64::MAX)
    }

    /// Prepares `compaction` of the current snapshot and commits it.
    fn compact(&self, compaction: Compaction) -> Committed {
        let base = self.snapshot();
        let prepared = ShardRegistry::prepare_compaction(&base, compaction, &self.overlap(), 2)
            .unwrap()
            .unwrap();
        drop(base);
        self.registry.commit_compaction(tenant(), prepared).unwrap()
    }

    /// Merges every segment into one.
    fn compact_all(&self) {
        let segments = self.snapshot().superindex().segments().to_vec();
        assert_eq!(
            self.compact(Compaction::Merge(segments)),
            Committed::Applied
        );
    }

    fn superindex_charge(&self) -> u64 {
        self.managed.usage().classes[MemoryClass::Superindex as usize]
    }

    /// With no old snapshot held: managed memory holds the loaded shards' readers and, for each
    /// segment, the larger of its bytes and what its live shards declare: its bytes and the
    /// tenant's slack. The overlap pool holds nothing.
    fn assert_funded(&self) {
        let snapshot = self.snapshot();
        let index = snapshot.superindex();
        let readers: u64 = snapshot
            .active()
            .flat_map(|(_, shards)| shards)
            .map(|s| s.reader.memory_charge_bytes().unwrap())
            .sum();
        let funded: u64 = index
            .segments()
            .iter()
            .map(|s| s.memory_charge_bytes().max(index.live_declared(s)))
            .sum();
        assert_eq!(funded, index.segment_bytes() + index.slack_bytes());
        assert_eq!(self.superindex_charge(), funded);
        assert_eq!(self.managed.usage().used, readers + funded);
        assert_eq!(self.pool.usage().used, 0);
    }

    /// What the loaded shards `which` declare: their readers and superindex shares.
    fn declared(&self, which: &[usize]) -> u64 {
        which
            .iter()
            .map(|&i| self.shards[i].0.resident_bytes())
            .sum()
    }
}

fn distinct(i: usize) -> Vec<corfedo_shard::FileInput> {
    vec![
        file(
            "src/a.rs",
            &format!("fn unique{i:04}() {{ let value{i} = {i} * {i}; }} // shared words"),
        ),
        file(
            "src/b.rs",
            &format!("struct Only{i:04}Type {{ field_{i}: u{i} }}"),
        ),
    ]
}

fn identical(_: usize) -> Vec<corfedo_shard::FileInput> {
    vec![file(
        "src/a.rs",
        "fn alpha() { let beta = gamma(delta); } // the same words in every shard",
    )]
}

#[test]
fn loads_cannot_spend_what_installed_shards_declare() {
    let node = Node::new(6, distinct);
    let all: Vec<_> = (0..6).collect();
    node.load(&all);
    let declared = node.declared(&all);
    // The declared superindex share beyond each one-shard segment stays charged as slack.
    assert!(node.snapshot().superindex().slack_bytes() > 0);
    assert_eq!(node.managed.usage().used, declared);
    node.assert_funded();
    // A compaction keeps the declared share charged: the new segment and its slack.
    node.compact_all();
    assert_eq!(node.snapshot().superindex().segment_count(), 1);
    assert_eq!(node.managed.usage().used, declared);
    node.assert_funded();
    // So a load can take only what the installed shards leave.
    let free = node.managed.usage().capacity - declared;
    let limit = node.managed.usage().capacity;
    assert_eq!(
        node.managed
            .reserve_within(free + 1, MemoryClass::Loading, limit)
            .unwrap_err(),
        MemoryError::Busy
    );
    assert!(
        node.managed
            .reserve_within(free, MemoryClass::Loading, limit)
            .is_ok()
    );
}

#[test]
fn removing_shards_of_a_segment_frees_their_declared_share_at_once() {
    let node = Node::new(8, identical);
    let all: Vec<_> = (0..8).collect();
    node.load(&all);
    node.compact_all();
    node.assert_funded();
    let used = node.managed.usage().used;
    node.place(&[0, 1, 2, 3]);
    let snapshot = node.snapshot();
    let index = snapshot.superindex();
    // The segment is not rewritten: it still holds the removed shards' postings, but its live
    // shards declare more than its bytes, so their slack covers it.
    assert_eq!(index.segment_count(), 1);
    assert_eq!(index.segments()[0].shard_ordinals().len(), 8);
    assert!(index.segments()[0].memory_charge_bytes() < index.live_declared(&index.segments()[0]));
    drop(snapshot);
    assert_eq!(
        node.managed.usage().used,
        used - node.declared(&[4, 5, 6, 7])
    );
    node.assert_funded();
}

#[test]
fn a_rewrite_that_shrinks_commits_and_a_pinned_replaced_segment_holds_only_overlap() {
    let node = Node::new(8, distinct);
    let all: Vec<_> = (0..8).collect();
    node.load(&all);
    node.compact_all();
    node.place(&[0]);
    node.assert_funded();
    let pinned = node.snapshot();
    let replaced = pinned.superindex().segments()[0].clone();
    // The removed shards' postings outweigh what the remaining shards declare.
    assert!(replaced.memory_charge_bytes() > pinned.superindex().live_declared(&replaced));
    let managed = node.managed.usage().used;
    assert_eq!(
        node.compact(Compaction::Rewrite(replaced.clone())),
        Committed::Applied
    );
    let index = node.snapshot().superindex().clone();
    let rewritten = &index.segments()[0];
    assert_eq!(rewritten.shard_ordinals().len(), 1);
    assert!(rewritten.memory_charge_bytes() < replaced.memory_charge_bytes());
    // The rewrite freed managed memory at once; the replaced segment, which `pinned` holds like a
    // running query, is charged to the overlap pool only.
    let funded = rewritten
        .memory_charge_bytes()
        .max(index.live_declared(rewritten));
    assert_eq!(
        node.managed.usage().used,
        managed - replaced.memory_charge_bytes() + funded
    );
    assert_eq!(node.pool.usage().used, replaced.memory_charge_bytes());
    drop((pinned, replaced, index));
    node.assert_funded();
}

#[test]
fn removals_between_prepare_and_commit_abort_cleanly() {
    let node = Node::new(6, distinct);
    node.load(&[0, 1, 2, 3, 4, 5]);
    // Shard 5's one-shard segment is removed after the merge of every segment is prepared.
    let base = node.snapshot();
    let all = base.superindex().segments().to_vec();
    // The prepared compaction holds shard 5's segment and reader like a query until it is
    // dropped; they stay in managed memory, as a removed shard's segment does.
    let removed = base.loaded_shard(node.shards[5].0.id()).unwrap();
    let pinned = removed.reader.memory_charge_bytes().unwrap()
        + all
            .iter()
            .find(|s| s.shard_ordinals() == [removed.ordinal])
            .unwrap()
            .memory_charge_bytes();
    let prepared =
        ShardRegistry::prepare_compaction(&base, Compaction::Merge(all), &node.overlap(), 2)
            .unwrap()
            .unwrap();
    drop(base);
    assert!(node.pool.usage().used > 0);
    node.place(&[0, 1, 2, 3, 4]);
    let current = node.snapshot();
    let used = node.managed.usage().used;
    assert_eq!(
        node.registry.commit_compaction(tenant(), prepared).unwrap(),
        Committed::Stale
    );
    assert!(Arc::ptr_eq(&node.snapshot(), &current));
    assert_eq!(node.managed.usage().used, used - pinned);
    assert_eq!(node.pool.usage().used, 0);
    drop(current);
    node.assert_funded();
}

#[test]
fn a_shard_removed_from_a_merged_input_after_prepare_commits_masked() {
    // The shards share their keys, so the new segment stays within what its live shards declare
    // although it keeps the removed shard's postings.
    let node = Node::new(5, identical);
    node.load(&[0, 1, 2, 3, 4]);
    // Shards 0, 1 and 2 share one segment.
    let snapshot = node.snapshot();
    let first: Vec<Segment> = (0..3)
        .map(|i| {
            let ordinal = snapshot
                .loaded_shard(node.shards[i].0.id())
                .unwrap()
                .ordinal;
            snapshot
                .superindex()
                .segments()
                .iter()
                .find(|s| s.shard_ordinals() == [ordinal])
                .unwrap()
                .clone()
        })
        .collect();
    drop(snapshot);
    assert_eq!(node.compact(Compaction::Merge(first)), Committed::Applied);
    let base = node.snapshot();
    let all = base.superindex().segments().to_vec();
    assert_eq!(all.len(), 3);
    let prepared =
        ShardRegistry::prepare_compaction(&base, Compaction::Merge(all), &node.overlap(), 2)
            .unwrap()
            .unwrap();
    drop(base);
    node.place(&[1, 2, 3, 4]);
    assert_eq!(
        node.registry.commit_compaction(tenant(), prepared).unwrap(),
        Committed::Applied
    );
    let index = node.snapshot().superindex().clone();
    assert_eq!(index.segment_count(), 1);
    assert_eq!(index.len(), 4);
    assert_eq!(index.segments()[0].shard_ordinals().len(), 5);
    assert_eq!(index.live_shards(&index.segments()[0]), 4);
    drop(index);
    node.assert_funded();
}

#[test]
fn staged_desired_sets_commit_only_onto_the_snapshots_they_were_staged_from() {
    let node = Node::new(4, distinct);
    node.load(&[0, 1, 2, 3]);
    let used = node.managed.usage().used;
    let current = node.snapshot();
    // Dropping a stage changes nothing.
    let mut staged = node.registry.stage_desired();
    staged
        .set_desired(tenant(), node.next_revision(), node.placements(&[0, 1]))
        .unwrap();
    assert_eq!(staged.snapshot(tenant()).superindex().len(), 2);
    drop(staged);
    assert!(Arc::ptr_eq(&node.snapshot(), &current));
    assert_eq!(node.managed.usage().used, used);
    // A stage whose base changed before its commit changes nothing.
    let mut staged = node.registry.stage_desired();
    staged
        .set_desired(tenant(), node.next_revision(), node.placements(&[0, 1]))
        .unwrap();
    node.compact_all();
    let compacted = node.snapshot();
    assert_eq!(
        node.registry.commit_desired(staged),
        Err(RegistryError::StaleRevision)
    );
    assert!(Arc::ptr_eq(&node.snapshot(), &compacted));
    drop((current, compacted));
    node.assert_funded();
    // A stage of the current snapshots commits, and the removed shards' slack goes at once.
    let used = node.managed.usage().used;
    let mut staged = node.registry.stage_desired();
    staged
        .set_desired(tenant(), node.next_revision(), node.placements(&[0, 1]))
        .unwrap();
    node.registry.commit_desired(staged).unwrap();
    assert_eq!(node.snapshot().superindex().len(), 2);
    assert!(node.managed.usage().used < used);
    node.assert_funded();
}

#[test]
fn slack_follows_installs_reloads_removals_renumbering_and_compactions() {
    let node = Node::new(140, distinct);
    let all: Vec<_> = (0..140).collect();
    node.load(&all[..70]);
    node.assert_funded();
    node.load(&all);
    node.assert_funded();
    // Merges of some segments.
    let segments = node.snapshot().superindex().segments().to_vec();
    assert_eq!(
        node.compact(Compaction::Merge(segments[..64].to_vec())),
        Committed::Applied
    );
    assert_eq!(
        node.compact(Compaction::Merge(segments[64..72].to_vec())),
        Committed::Applied
    );
    drop(segments);
    node.assert_funded();
    // A reload replaces a shard's one-shard segment and its slack.
    let token = node
        .place(&all)
        .into_iter()
        .find(|t| t.artifact.id() == node.shards[100].0.id())
        .unwrap();
    node.registry
        .install_prepared(&token, node.prepare(100))
        .unwrap();
    node.assert_funded();
    // Removing most shards renumbers the rest densely.
    let kept: Vec<_> = (0..140).filter(|i| i % 5 == 0).collect();
    node.place(&kept);
    let index: Superindex = node.snapshot().superindex().clone();
    assert_eq!(index.len(), kept.len());
    assert_eq!(index.ordinal_universe() as usize, kept.len());
    drop(index);
    node.assert_funded();
    node.compact_all();
    node.assert_funded();
    assert_eq!(node.managed.usage().used, node.declared(&kept));
}

#[test]
fn a_compaction_on_a_full_node_runs_in_the_overlap_pool_and_keeps_the_declared_share_charged() {
    let budget = MemoryBudget::new(16 * 1024 * 1024);
    let registry = ShardRegistry::new();
    let fixtures: Vec<_> = (1..=3)
        .map(|i| {
            fixture(
                identity(i, i as u128),
                0,
                1,
                vec![file("a.rs", "alpha beta gamma")],
            )
        })
        .collect();
    let tokens = registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            fixtures
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    for (token, f) in tokens.iter().map(|t| {
        (
            t,
            fixtures
                .iter()
                .find(|f| f.reference.id() == t.artifact.id())
                .unwrap(),
        )
    }) {
        // The fixture reader is shared, so prepare a second owner through encoded bytes.
        let input = fixture_with_id(
            f.reference.content().clone(),
            0,
            1,
            vec![file("a.rs", "alpha beta gamma")],
            f.reference.id(),
        );
        let prepared = PreparedShard::with_memory_charge(
            Arc::try_unwrap(input.reader).ok().unwrap(),
            budget.reserve(1024 * 1024, MemoryClass::Loading).unwrap(),
        )
        .unwrap();
        registry.install_prepared(token, prepared).unwrap();
    }
    let old = registry.snapshot(tenant());
    let index = old.superindex();
    let declared: u64 = old
        .active()
        .flat_map(|(_, shards)| shards)
        .map(|s| s.reader.superindex_bytes())
        .sum();
    // Each shard's declared superindex share is charged: its one-shard segment and its slack.
    let superindex = || budget.usage().classes[MemoryClass::Superindex as usize];
    assert!(index.slack_bytes() > 0);
    assert_eq!(superindex(), index.segment_bytes() + index.slack_bytes());
    assert_eq!(superindex(), declared);
    // Managed memory is full; the compaction uses only the overlap pool.
    let blocker = budget
        .reserve(
            budget.usage().capacity - budget.usage().used,
            MemoryClass::Building,
        )
        .unwrap();
    let pool = MemoryBudget::new(1024 * 1024);
    let overlap = Overlap::new(pool.clone(), u64::MAX);
    let compaction = || Compaction::Merge(index.segments().to_vec());
    // Overlap that other owners hold defers it.
    let held = pool
        .reserve(pool.usage().capacity, MemoryClass::Building)
        .unwrap();
    assert!(matches!(
        ShardRegistry::prepare_compaction(&old, compaction(), &overlap, 1),
        Err(CompactionError::Memory(MemoryError::Busy))
    ));
    assert_eq!(pool.usage().used, pool.usage().capacity);
    drop(held);
    let prepared = ShardRegistry::prepare_compaction(&old, compaction(), &overlap, 1)
        .unwrap()
        .unwrap();
    assert_eq!(
        registry.commit_compaction(tenant(), prepared).unwrap(),
        Committed::Applied
    );
    let next = registry.snapshot(tenant());
    assert_eq!(next.superindex().segment_count(), 1);
    // The new segment and the slack of its shards take the inputs' managed charges; the
    // replaced segments, which the old snapshot still holds, moved to the overlap pool.
    assert_eq!(budget.usage().used, budget.usage().capacity);
    assert_eq!(
        superindex(),
        next.superindex().segment_bytes() + next.superindex().slack_bytes()
    );
    assert_eq!(superindex(), declared);
    assert_eq!(pool.usage().used, index.segment_bytes());
    drop(old);
    assert_eq!(pool.usage().used, 0);
    drop((blocker, next, registry));
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn an_uncharged_compaction_of_charged_segments_is_refused_and_moves_no_charge() {
    let node = Node::new(4, distinct);
    node.load(&[0, 1, 2, 3]);
    let before = node.snapshot();
    assert_eq!(
        node.registry.compact(tenant()),
        Err(CompactionError::Memory(MemoryError::Unaccounted))
    );
    assert!(Arc::ptr_eq(&node.snapshot(), &before));
    drop(before);
    node.assert_funded();
}

#[test]
fn slack_of_another_budget_fails_its_batch_and_moves_no_charge() {
    let node = Node::new(3, distinct);
    node.load(&[0]);
    let tokens = node.place(&[0, 1, 2]);
    let token = |i: usize| {
        tokens
            .iter()
            .find(|t| t.artifact.id() == node.shards[i].0.id())
            .unwrap()
            .clone()
    };
    // Shard 2's load is charged to another budget.
    let other = MemoryBudget::new(64 * 1024 * 1024);
    let (reference, files) = &node.shards[2];
    let input = fixture_with_id(
        reference.content().clone(),
        0,
        1,
        files.clone(),
        reference.id(),
    );
    let charge = other
        .reserve(reference.resident_bytes(), MemoryClass::Loading)
        .unwrap();
    let foreign =
        PreparedShard::with_memory_charge(Arc::try_unwrap(input.reader).ok().unwrap(), charge)
            .unwrap();
    let results = node.registry.install_batch(
        tenant(),
        vec![(token(1), node.prepare(1)), (token(2), foreign)],
    );
    assert_eq!(
        results,
        vec![Err(RegistryError::Memory(MemoryError::Unaccounted)); 2]
    );
    assert_eq!(node.snapshot().superindex().len(), 1);
    assert_eq!(other.usage().used, 0);
    node.assert_funded();
}

#[test]
fn an_uncharged_shard_cannot_join_a_charged_tenant() {
    let node = Node::new(2, distinct);
    node.load(&[0]);
    let tokens = node.place(&[0, 1]);
    let token = tokens
        .iter()
        .find(|t| t.artifact.id() == node.shards[1].0.id())
        .unwrap();
    let (reference, files) = &node.shards[1];
    let input = fixture_with_id(
        reference.content().clone(),
        0,
        1,
        files.clone(),
        reference.id(),
    );
    assert_eq!(
        node.registry.install(token, input.reader),
        Err(RegistryError::Memory(MemoryError::Unaccounted))
    );
    assert_eq!(node.snapshot().superindex().len(), 1);
    node.assert_funded();
}

#[test]
fn a_split_rewrite_commits_funded_and_moves_the_replaced_segment_to_its_pool() {
    // Shards small enough that a part's scratch shrinks with its shards.
    let all: Vec<usize> = (0..256).collect();
    let node = Node::new(all.len(), |i| {
        vec![file("a.rs", &format!("uniq{i:03}zz shared"))]
    });
    node.load(&all);
    node.compact_all();
    // Shard 0 is removed from the one segment.
    node.place(&all[1..]);
    let base = node.snapshot();
    let index = base.superindex();
    let segment = index.segments()[0].clone();
    // A pool just below what a rewrite of the whole segment reserves.
    let fits = |limit: u64| {
        let overlap = Overlap::limited(limit, u64::MAX);
        (index.merge(std::slice::from_ref(&segment), u64::MAX, &overlap, 1)).is_ok()
    };
    let (mut low, mut high) = (0, 1 << 30);
    while low < high {
        let mid = (low + high) / 2;
        if fits(mid) {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    let pool = MemoryBudget::new(low - 1);
    let compaction = Compaction::Rewrite(segment.clone());
    let overlap = Overlap::new(pool.clone(), u64::MAX);
    let prepared = ShardRegistry::prepare_compaction(&base, compaction, &overlap, 1)
        .unwrap()
        .unwrap();
    let parts = prepared.outputs();
    assert!(parts >= 2, "{parts}");
    assert_eq!(
        node.registry.commit_compaction(tenant(), prepared).unwrap(),
        Committed::Applied
    );
    assert_eq!(node.snapshot().superindex().segment_count(), parts);
    // The old snapshot holds the replaced segment, charged to the pool.
    assert_eq!(pool.usage().used, segment.memory_charge_bytes());
    drop((base, segment));
    assert_eq!(pool.usage().used, 0);
    node.assert_funded();
}

#[test]
fn a_merge_rebased_onto_removals_may_be_unfunded_and_a_fresh_one_commits() {
    // 128 shards of one key in one segment, and a shard with many keys and another shard in a
    // second: once merged, the shard with many keys takes a local ordinal of 128, whose postings
    // take more bytes than in its own segment.
    let mut seed = Seed(67213);
    let text: String = (0..35_000)
        .map(|_| (b'a' + seed.next(26) as u8) as char)
        .collect();
    let node = Node::new(130, |i| match i {
        128 => vec![file("a.rs", &text)],
        129 => vec![file("a.rs", "bbbb")],
        _ => vec![file("a.rs", "aaaa")],
    });
    let all: Vec<usize> = (0..130).collect();
    node.load(&all);
    // The segments holding the shards `shards`.
    let holding = |shards: std::ops::Range<usize>| {
        let snapshot = node.snapshot();
        let ordinals: Vec<u32> = shards
            .map(|i| {
                snapshot
                    .loaded_shard(node.shards[i].0.id())
                    .unwrap()
                    .ordinal
            })
            .collect();
        let segments = snapshot.superindex().segments();
        (segments.iter())
            .filter(|s| s.shard_ordinals().iter().any(|o| ordinals.contains(o)))
            .cloned()
            .collect::<Vec<_>>()
    };
    let merge = |inputs: &[Segment]| Compaction::Merge(inputs.to_vec());
    assert_eq!(node.compact(merge(&holding(0..128))), Committed::Applied);
    assert_eq!(node.compact(merge(&holding(128..130))), Committed::Applied);
    let base = node.snapshot();
    let inputs = base.superindex().segments().to_vec();
    assert_eq!(inputs.len(), 2);
    let prepare = |base: &Arc<SearchSnapshot>| {
        ShardRegistry::prepare_compaction(base, merge(&inputs), &node.overlap(), 1)
            .unwrap()
            .unwrap()
    };
    let prepared = prepare(&base);
    drop(base);
    // Removals leave both inputs in place with fewer live shards; the prepared segment still
    // holds the removed shards' postings, beyond what the inputs and their slack fund.
    node.place(&[0, 129]);
    let current = node.snapshot();
    let ids = |segments: &[Segment]| segments.iter().map(Segment::id).collect::<Vec<_>>();
    assert_eq!(ids(current.superindex().segments()), ids(&inputs));
    assert_eq!(
        node.registry.commit_compaction(tenant(), prepared).unwrap(),
        Committed::Unfunded
    );
    assert_eq!(node.pool.usage().used, 0);
    assert_eq!(
        node.registry
            .commit_compaction(tenant(), prepare(&current))
            .unwrap(),
        Committed::Applied
    );
    drop((current, inputs));
    node.assert_funded();
}
