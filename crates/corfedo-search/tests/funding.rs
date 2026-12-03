//! Superindex funding: loads charge each shard's declared bytes in managed memory, the registry
//! keeps the declared superindex share beyond the segments' bytes as the tenant's slack, and
//! compactions run in a separate overlap pool and leave the replaced segments there.
mod common;
use common::*;
use corfedo_model::*;
use corfedo_search::registry::{
    Compaction, InstallToken, Placement, PreparedShard, RegistryError, SearchSnapshot,
    ShardRegistry,
};
use corfedo_search::superindex::{Overlap, Segment, Superindex};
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

    /// Places and loads the shards `keep`, publishing the loads in one batch.
    fn load(&self, keep: &[usize]) {
        let tokens = self.place(keep);
        let batch: Vec<_> = tokens
            .iter()
            .map(|t| {
                let i = self
                    .shards
                    .iter()
                    .position(|(r, _)| r.id() == t.artifact.id())
                    .unwrap();
                (t.clone(), self.prepare(i))
            })
            .collect();
        let results = self.registry.install_batch(tenant(), batch);
        assert!(results.into_iter().all(|r| r.is_ok()));
    }

    fn snapshot(&self) -> Arc<SearchSnapshot> {
        self.registry.snapshot(tenant())
    }

    fn overlap(&self) -> Overlap {
        Overlap {
            budget: Some(self.pool.clone()),
            limit: self.pool.usage().capacity,
        }
    }

    /// Prepares `compaction` of the current snapshot and commits it.
    fn compact(&self, compaction: Compaction) -> bool {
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
        assert!(self.compact(Compaction::Merge(segments)));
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
    assert!(node.compact(Compaction::Rewrite(replaced.clone())));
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
    assert!(!node.registry.commit_compaction(tenant(), prepared).unwrap());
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
    assert!(node.compact(Compaction::Merge(first)));
    let base = node.snapshot();
    let all = base.superindex().segments().to_vec();
    assert_eq!(all.len(), 3);
    let prepared =
        ShardRegistry::prepare_compaction(&base, Compaction::Merge(all), &node.overlap(), 2)
            .unwrap()
            .unwrap();
    drop(base);
    node.place(&[1, 2, 3, 4]);
    assert!(node.registry.commit_compaction(tenant(), prepared).unwrap());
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
    assert!(node.compact(Compaction::Merge(segments[..64].to_vec())));
    assert!(node.compact(Compaction::Merge(segments[64..72].to_vec())));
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
