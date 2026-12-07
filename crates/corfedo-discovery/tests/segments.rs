//! A module index's builds and segments: per repository the chosen build, removals and reloads,
//! merges within what their builds declare, and the charges a compaction's commit moves.
mod common;
use common::*;
use corfedo_discovery::{index::*, *};
use corfedo_model::*;
use std::sync::Arc;

fn revision(r: u64) -> AssignmentRevision {
    AssignmentRevision::new(r).unwrap()
}

fn modules(id: u64, term: &str, n: usize) -> Vec<corfedo_module_extract::ModuleMetadata> {
    (0..n)
        .map(|i| {
            module(
                id,
                &format!("src/m{i:02}"),
                &format!("{term}{}", i % 3),
                100 + i as u32,
            )
        })
        .collect()
}

const TEXTS: [&str; 5] = [
    "alpha0 handler",
    "beta1",
    "gamma2 framework",
    "alpha1 beta2",
    "http",
];

/// Every ranking of `TEXTS` over repositories 1 to 3.
fn rankings(index: &DiscoverySnapshot) -> Vec<ModuleRanking> {
    TEXTS
        .iter()
        .flat_map(|t| [false, true].map(|p| rank(index, &[1, 2, 3], t, p).0))
        .collect()
}

/// Partition 0s of repository 1 (two builds), 2 and 3.
fn readers() -> Vec<Arc<corfedo_shard::ShardReader>> {
    vec![
        partition_zero(1, 10, "acme/one", &modules(1, "alpha", 9)),
        partition_zero(1, 11, "acme/one", &modules(1, "beta", 7)),
        partition_zero(2, 20, "acme/two", &modules(2, "alpha", 12)),
        partition_zero(3, 30, "other/three", &modules(3, "gamma", 5)),
    ]
}

fn index_of(readers: &[(u64, Arc<corfedo_shard::ShardReader>)]) -> DiscoverySnapshot {
    DiscoverySnapshot::new(tenant())
        .update(
            &[],
            &[],
            readers
                .iter()
                .map(|(r, reader)| (revision(*r), segment(reader.clone())))
                .collect(),
        )
        .unwrap()
}

#[test]
fn a_repository_ranks_its_pinned_build_only() {
    let r = readers();
    // The later build of repository 1 at the same revision, and the earlier one at a later
    // revision.
    let both = index_of(&[
        (1, r[0].clone()),
        (1, r[1].clone()),
        (1, r[2].clone()),
        (1, r[3].clone()),
    ]);
    let chosen = index_of(&[(1, r[1].clone()), (1, r[2].clone()), (1, r[3].clone())]);
    assert_eq!(both.builds(), chosen.builds());
    assert_eq!(both.module_count(), 7 + 12 + 5);
    assert_eq!(rankings(&both), rankings(&chosen));
    // The rankings pin the chosen builds. A merged segment that also holds the build that is
    // not chosen counts only the pinned one's modules in the statistics.
    assert_eq!(rankings(&compacted(&both)), rankings(&chosen));
    let revised = both
        .update(&[], &[(r[0].reference().id(), revision(2))], vec![])
        .unwrap();
    let earlier = index_of(&[(1, r[0].clone()), (1, r[2].clone()), (1, r[3].clone())]);
    assert_eq!(rankings(&revised), rankings(&earlier));
    assert_ne!(revised.build_set(), both.build_set());
}

#[test]
fn removed_builds_leave_the_ranking_and_a_rewrite_reclaims_them() {
    let r = readers();
    let index = index_of(&[(1, r[1].clone()), (1, r[2].clone()), (1, r[3].clone())]);
    let merged = compacted(&index);
    let removed = merged
        .update(&[r[2].reference().id()], &[], vec![])
        .unwrap();
    let without = index_of(&[(1, r[1].clone()), (1, r[3].clone())]);
    assert_eq!(rankings(&removed), rankings(&without));
    let segment = removed.segments()[0].clone();
    assert_eq!(
        (
            removed.live_builds(&segment),
            removed.segment_builds(&segment)
        ),
        (2, 3)
    );
    let rewritten = removed
        .merge(std::slice::from_ref(&segment), &Overlap::unlimited(), 1)
        .unwrap();
    let rewritten = removed
        .replacement(
            std::slice::from_ref(&segment),
            rewritten.into_iter().collect(),
            None,
        )
        .unwrap()
        .fund(None)
        .0;
    let rest = rewritten.segments()[0].clone();
    assert_eq!(rewritten.segment_builds(&rest), 2);
    assert!(rest.memory_charge_bytes() < segment.memory_charge_bytes());
    assert_eq!(rankings(&rewritten), rankings(&without));
    // Removing every build drops the segment.
    let empty = rewritten
        .update(&[r[1].reference().id(), r[3].reference().id()], &[], vec![])
        .unwrap();
    assert_eq!(empty.segment_count(), 0);
    assert!(
        rankings(&empty)
            .iter()
            .all(|r| *r == ModuleRanking::Ranked(vec![]))
    );
}

#[test]
fn a_reloaded_partition_zero_replaces_its_build() {
    let r = readers();
    let index = index_of(&[(1, r[2].clone())]);
    let merged = compacted(&index);
    let reloaded = merged
        .update(&[], &[], vec![(revision(1), segment(r[2].clone()))])
        .unwrap();
    assert_eq!(reloaded.builds(), index.builds());
    // The merged segment holds the replaced build, which is no longer loaded.
    assert_eq!(reloaded.segment_count(), 1);
    assert!(reloaded.segments()[0].is_build());
    assert_eq!(rankings(&reloaded), rankings(&index));
}

#[test]
fn a_segment_of_another_tenant_is_rejected() {
    let r = readers();
    let other: TenantId = "22222222-2222-4222-8222-222222222222".parse().unwrap();
    assert!(matches!(
        DiscoverySnapshot::new(other).update(&[], &[], vec![(revision(1), segment(r[0].clone()))]),
        Err(DiscoveryError::Invalid(_))
    ));
}

#[test]
fn a_merged_segment_stays_within_what_its_builds_declare() {
    let r = readers();
    let index = index_of(&[(1, r[1].clone()), (1, r[2].clone()), (1, r[3].clone())]);
    let declared: u64 = r[1..].iter().map(|r| r.module_share_bytes()).sum();
    let inputs = index.segments().to_vec();
    assert_eq!(
        inputs.iter().map(|s| index.merge_bytes(s)).sum::<u64>(),
        declared
    );
    let merged = index
        .merge(&inputs, &Overlap::unlimited(), 1)
        .unwrap()
        .unwrap();
    let bytes = merged.segment().memory_charge_bytes();
    assert!(bytes <= declared, "{bytes} > {declared}");
    assert!(index.merge_reservation_bytes(&inputs, 1, u64::MAX) >= bytes);
    assert!(matches!(
        index.merge(&inputs, &Overlap::limited(u64::MAX, bytes - 1), 1),
        Err(CompactionError::OverCap)
    ));
    assert!(matches!(
        index.merge(&inputs, &Overlap::limited(bytes, u64::MAX), 1),
        Err(CompactionError::OverReserve)
    ));
}

#[test]
fn a_commit_moves_the_charges_that_fund_the_new_segment() {
    let managed = MemoryBudget::new(1 << 30);
    let pool = MemoryBudget::new(1 << 30);
    let r = readers();
    let mut slack: Option<MemoryCharge> = None;
    let mut inserted = vec![];
    for reader in &r[1..] {
        let mut charge = managed
            .reserve(reader.module_share_bytes(), MemoryClass::Modules)
            .unwrap();
        let segment = Segment::build(reader.clone(), |bytes| {
            charge.split(bytes, MemoryClass::Modules).map(Some)
        })
        .unwrap();
        match &mut slack {
            Some(slack) => slack.absorb(charge).unwrap(),
            None => slack = Some(charge),
        }
        inserted.push((revision(1), segment));
    }
    let empty = DiscoverySnapshot::new(tenant());
    let segments: Vec<&Segment> = inserted.iter().map(|(_, s)| s).collect();
    assert!(empty.admits(&segments, &[], slack.as_ref()));
    let index = empty.update(&[], &[], inserted).unwrap();
    let declared: u64 = r[1..].iter().map(|r| r.module_share_bytes()).sum();
    assert_eq!(managed.usage().used, declared);
    assert_eq!(index.slack_bytes(), slack.as_ref().unwrap().bytes());
    let inputs = index.segments().to_vec();
    let merged = index
        .merge(&inputs, &Overlap::new(pool.clone(), 1 << 29), 1)
        .unwrap();
    assert!(pool.usage().used > 0);
    let (next, slack) = index
        .replacement(&inputs, merged.into_iter().collect(), slack.as_ref())
        .unwrap()
        .fund(slack);
    // Managed memory still holds exactly the declared shares: the new segment and the slack.
    assert_eq!(managed.usage().used, declared);
    assert_eq!(next.slack_bytes(), slack.as_ref().unwrap().bytes());
    assert_eq!(next.segment_bytes() + next.slack_bytes(), declared);
    // The replaced inputs are in the overlap pool until the old index drops them.
    drop(index);
    drop(inputs);
    assert_eq!(pool.usage().used, 0);
    assert_eq!(
        rankings(&next),
        rankings(&index_of(&[
            (1, r[1].clone()),
            (1, r[2].clone()),
            (1, r[3].clone())
        ]))
    );
}

#[test]
fn a_stale_or_unaccounted_commit_is_refused() {
    let r = readers();
    let index = index_of(&[(1, r[2].clone()), (1, r[3].clone())]);
    let inputs = index.segments().to_vec();
    let merged = index.merge(&inputs, &Overlap::unlimited(), 1).unwrap();
    let next = index
        .replacement(&inputs, merged.into_iter().collect(), None)
        .unwrap()
        .fund(None)
        .0;
    let again = next
        .merge(next.segments(), &Overlap::unlimited(), 1)
        .unwrap();
    assert!(matches!(
        next.replacement(&inputs, again.into_iter().collect(), None),
        Err(Refusal::Stale)
    ));
    let pool = MemoryBudget::new(1 << 30);
    let charged = next
        .merge(next.segments(), &Overlap::new(pool, 1 << 29), 1)
        .unwrap();
    assert!(matches!(
        next.replacement(next.segments(), charged.into_iter().collect(), None),
        Err(Refusal::Unaccounted)
    ));
}

#[test]
fn a_stopped_merge_ends_without_a_segment_and_holds_nothing() {
    let r = readers();
    let index = index_of(&[(1, r[1].clone()), (1, r[2].clone()), (1, r[3].clone())]);
    let pool = MemoryBudget::new(1 << 30);
    let overlap = Overlap::new(pool.clone(), 1 << 29);
    let error = index
        .merge(index.segments(), &overlap, Workers::from(4).until(|| true))
        .unwrap_err();
    assert_eq!(error, CompactionError::Stopped);
    assert!(!error.refused());
    assert_eq!(pool.usage().used, 0);
    let merged = index
        .merge(index.segments(), &overlap, Workers::from(4).until(|| false))
        .unwrap();
    assert!(merged.is_some());
}
