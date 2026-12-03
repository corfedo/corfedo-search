//! Merges, rewrites, replacements and renumberings of superindex segments.
use crate::common::*;
use corfedo_model::*;
use corfedo_search::{SearchEngine, plan::QueryPlan, superindex::*};
use std::collections::BTreeSet;
fn unique_candidates(index: &Superindex, i: usize) -> Vec<ArtifactId> {
    let plan = QueryPlan::new(literal_query(&format!("uniq{i:02}zz"))).unwrap();
    let mut meter =
        WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
    let set = plan.candidate_shards(index, &mut meter).unwrap();
    (0..index.ordinal_universe())
        .filter(|o| set.contains(*o) && index.slots()[*o as usize].is_some())
        .map(|o| index.slots()[o as usize].unwrap())
        .collect()
}

fn unique_fixtures(n: u64) -> Vec<Fixture> {
    (0..n)
        .map(|i| {
            let text = format!("uniq{i:02}zz shared");
            fixture(
                identity(i + 1, u128::from(i)),
                0,
                1,
                vec![file("a.rs", &text)],
            )
        })
        .collect()
}

#[test]
fn a_merge_applies_onto_shards_installed_and_removed_meanwhile() {
    let fixtures = unique_fixtures(11);
    let mut base = Superindex::default();
    for f in &fixtures[..9] {
        base.insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let first = base.segments()[..4].to_vec();
    let merged = base
        .merge(&first, u64::MAX, &Overlap::unlimited(), 1)
        .unwrap();
    let base = base.replace(&first, merged.into_iter().collect()).unwrap();
    // The merged segment of shards 0–3 and the one-shard segments of shards 4 and 5.
    let inputs = base.segments()[..3].to_vec();
    let merged = base
        .merge(&inputs, u64::MAX, &Overlap::unlimited(), 1)
        .unwrap();
    let mut current = base.clone();
    for f in &fixtures[9..] {
        current
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    // Shard 2 leaves the merged segment present; shard 9 was never an input.
    current.remove(2).unwrap();
    current.remove(9).unwrap();
    let replaced = current
        .replace(&inputs, merged.into_iter().collect())
        .unwrap();
    assert_eq!(replaced.segment_count(), 5);
    assert_eq!(replaced.slots(), current.slots());
    for (i, f) in fixtures.iter().enumerate() {
        let expected: Vec<_> = if i == 2 || i == 9 {
            vec![]
        } else {
            vec![f.reference.id()]
        };
        assert_eq!(unique_candidates(&current, i), expected, "uncompacted {i}");
        assert_eq!(unique_candidates(&replaced, i), expected, "merged {i}");
    }
    // A superindex that no longer holds the inputs takes none of them.
    assert!(replaced.replace(&inputs, vec![]).is_none());
}

#[test]
fn a_merge_whose_input_was_dropped_or_replaced_is_not_applied() {
    let fixtures = unique_fixtures(3);
    let mut base = Superindex::default();
    for f in &fixtures {
        base.insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let (first, second) = (base.segments()[0].clone(), base.segments()[1].clone());
    let rewritten = base.merge(
        std::slice::from_ref(&first),
        u64::MAX,
        &Overlap::unlimited(),
        1,
    );
    let current = base
        .replace(
            std::slice::from_ref(&first),
            rewritten.unwrap().into_iter().collect(),
        )
        .unwrap();
    // A merge prepared from `base` would hold the first shard twice in `current`.
    let inputs = vec![first, second];
    let merged = base
        .merge(&inputs, u64::MAX, &Overlap::unlimited(), 1)
        .unwrap();
    assert!(
        current
            .replace(&inputs, merged.into_iter().collect())
            .is_none()
    );
    // The second shard's removal drops its one-shard segment, an input.
    let mut current = base.clone();
    current.remove(1).unwrap();
    let merged = base
        .merge(&inputs, u64::MAX, &Overlap::unlimited(), 1)
        .unwrap();
    assert!(
        current
            .replace(&inputs, merged.into_iter().collect())
            .is_none()
    );
}

#[test]
fn renumbering_keeps_payloads_and_old_snapshots_and_bounds_the_universe() {
    let fixtures = unique_fixtures(200);
    let mut index = Superindex::default();
    for f in &fixtures[..100] {
        index
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let all = index.segments().to_vec();
    let merged = index
        .merge(&all[..60], u64::MAX, &Overlap::unlimited(), 1)
        .unwrap();
    index = index
        .replace(&all[..60], merged.into_iter().collect())
        .unwrap();
    let merged = index.segments()[0].id();
    // Shards 0–39 sit in the merged segment, 60–79 in one-shard segments.
    for ordinal in (0..40).chain(60..80) {
        index.remove(ordinal).unwrap();
    }
    let old = index.clone();
    assert!(index.densify().is_none(), "a universe below 128 is kept");
    // Churn: reinstalling shards 80–99 under new ordinals until removed ones outnumber the live.
    let mut renumbered = 0;
    for round in 0..20 {
        for (i, f) in fixtures.iter().enumerate().skip(80).take(20) {
            let ordinal = index
                .slots()
                .iter()
                .position(|s| *s == Some(f.reference.id()))
                .unwrap() as u32;
            index.remove(ordinal).unwrap();
            index
                .insert(f.reference.id(), Segment::single(f.reader.clone()))
                .unwrap();
            if let Some(remap) = index.densify() {
                renumbered += 1;
                assert!(remap.iter().flatten().count() == index.len(), "{round} {i}");
            }
            let universe = index.ordinal_universe() as usize;
            assert!(universe < 128 || universe <= 2 * index.len(), "{round} {i}");
        }
    }
    assert!(renumbered > 0);
    assert_eq!(index.len(), 40);
    // The merged segment keeps its payload; its removed shards have no ordinal.
    let segment = index
        .segments()
        .iter()
        .find(|s| s.id() == old.segments()[0].id())
        .unwrap();
    assert_eq!(segment.id(), merged);
    assert_eq!(
        segment
            .shard_ordinals()
            .iter()
            .filter(|o| **o == u32::MAX)
            .count(),
        40
    );
    // Removed shards match in no snapshot; live ones in every snapshot, under their ordinals.
    for (i, f) in fixtures.iter().enumerate().take(100) {
        let expected: Vec<_> = if i < 40 || (60..80).contains(&i) {
            vec![]
        } else {
            vec![f.reference.id()]
        };
        assert_eq!(unique_candidates(&index, i), expected, "renumbered {i}");
        assert_eq!(unique_candidates(&old, i), expected, "old {i}");
    }
    // Three-character literals are prefix requirements.
    let prefix = |index: &Superindex, text: &str| {
        let mut meter =
            WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
        let set = QueryPlan::new(literal_query(text))
            .unwrap()
            .candidate_shards(index, &mut meter)
            .unwrap();
        (0..index.ordinal_universe())
            .filter(|o| set.contains(*o))
            .map(|o| index.slots()[o as usize].unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(prefix(&index, "q07"), vec![]);
    assert_eq!(prefix(&index, "q47"), vec![fixtures[47].reference.id()]);
    assert_eq!(prefix(&old, "q47"), vec![fixtures[47].reference.id()]);
}

#[test]
fn a_merge_prepared_before_removals_and_a_renumbering_commits_exact_candidates() {
    let fixtures = unique_fixtures(150);
    let mut base = Superindex::default();
    for f in &fixtures {
        base.insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let all = base.segments().to_vec();
    let merged = base
        .merge(&all[..100], u64::MAX, &Overlap::unlimited(), 1)
        .unwrap();
    let base = base
        .replace(&all[..100], merged.into_iter().collect())
        .unwrap();
    // A merge of the merged segment and shards 100–109, prepared before the removals.
    let inputs = base.segments()[..11].to_vec();
    let prepared = base
        .merge(&inputs, u64::MAX, &Overlap::unlimited(), 2)
        .unwrap();
    let mut current = base.clone();
    for ordinal in (0..80).chain(130..140) {
        current.remove(ordinal).unwrap();
    }
    assert!(current.densify().is_some());
    assert_eq!(current.ordinal_universe(), 60);
    let replaced = current
        .replace(&inputs, prepared.into_iter().collect())
        .unwrap();
    assert_eq!(replaced.segment_count(), 1 + 30);
    assert_eq!(replaced.live_shards(&replaced.segments()[0]), 30);
    for (i, f) in fixtures.iter().enumerate() {
        let expected: Vec<_> = if i < 80 || (130..140).contains(&i) {
            vec![]
        } else {
            vec![f.reference.id()]
        };
        assert_eq!(unique_candidates(&replaced, i), expected, "{i}");
    }
}

/// An overlap pool of `limit` bytes that charges nothing.
#[test]
fn a_merge_is_refused_above_its_bound_or_the_reserve() {
    let fixtures: Vec<_> = (0..3)
        .map(|i| {
            fixture(
                identity(i + 1, i as u128),
                0,
                1,
                vec![file("a.rs", &format!("alpha beta {i}"))],
            )
        })
        .collect();
    let mut index = Superindex::default();
    for f in &fixtures {
        index
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let inputs = index.segments().to_vec();
    let merged = index
        .merge(&inputs, u64::MAX, &Overlap::unlimited(), 1)
        .unwrap()
        .unwrap();
    let bytes = merged.segment().memory_charge_bytes();
    assert_eq!(
        index
            .merge(&inputs, bytes - 1, &Overlap::unlimited(), 1)
            .unwrap_err(),
        CompactionError::OverBound
    );
    assert_eq!(
        (index.merge(&inputs, bytes, &Overlap::limited(bytes, u64::MAX), 1)).unwrap_err(),
        CompactionError::OverReserve
    );
    assert!(
        index
            .merge(&inputs, bytes, &Overlap::unlimited(), 1)
            .is_ok()
    );
}

#[test]
fn a_rewrite_beyond_the_segment_cap_is_split_in_two() {
    use corfedo_search::registry::*;
    let registry = ShardRegistry::new();
    let fixtures: Vec<_> = (0..4)
        .map(|i| {
            fixture(
                identity(i + 1, i as u128),
                0,
                1,
                vec![file("a.rs", &format!("uniq{i:02}zz shared"))],
            )
        })
        .collect();
    let place = |revision: u64, kept: &[usize]| {
        registry
            .set_desired(
                tenant(),
                PlacementSnapshotRevision::new(revision).unwrap(),
                kept.iter()
                    .map(|&i| Placement {
                        artifact: fixtures[i].reference.clone(),
                        assignment_revision: AssignmentRevision::new(1).unwrap(),
                    })
                    .collect(),
            )
            .unwrap()
    };
    let token = |tokens: &[InstallToken], i: usize| {
        tokens
            .iter()
            .find(|t| t.artifact == fixtures[i].reference)
            .unwrap()
            .clone()
    };
    let tokens = place(1, &[0, 1, 2, 3]);
    for (i, f) in fixtures.iter().enumerate() {
        registry
            .install(&token(&tokens, i), f.reader.clone())
            .unwrap();
    }
    let ordinal = |i: usize| {
        registry
            .snapshot(tenant())
            .loaded_shard(fixtures[i].reference.id())
            .unwrap()
            .ordinal
    };
    // Shard 0 is removed, and shards 1, 2 and 3 share one segment.
    place(2, &[1, 2, 3]);
    let base = registry.snapshot(tenant());
    let inputs = base.superindex().segments().to_vec();
    assert!((1..4).all(|i| inputs.iter().any(|s| s.shard_ordinals() == [ordinal(i)])));
    let merged = ShardRegistry::prepare_compaction(
        &base,
        Compaction::Merge(inputs),
        &Overlap::unlimited(),
        1,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        registry.commit_compaction(tenant(), merged).unwrap(),
        Committed::Applied
    );
    // A segment cap just below the rewrite of the segment.
    let base = registry.snapshot(tenant());
    let index = base.superindex();
    let segment = index.segments()[0].clone();
    let whole = index
        .merge(
            std::slice::from_ref(&segment),
            u64::MAX,
            &Overlap::unlimited(),
            1,
        )
        .unwrap()
        .unwrap();
    let cap = whole.segment().memory_charge_bytes() - 1;
    let prepared = ShardRegistry::prepare_compaction(
        &base,
        Compaction::Rewrite(segment),
        &Overlap::limited(u64::MAX, cap),
        1,
    )
    .unwrap()
    .unwrap();
    assert_eq!(prepared.outputs(), 2);
    assert_eq!(
        registry.commit_compaction(tenant(), prepared).unwrap(),
        Committed::Applied
    );
    let index = registry.snapshot(tenant()).superindex().clone();
    let mut shards: Vec<_> = index
        .segments()
        .iter()
        .map(|s| {
            assert!(!s.is_single());
            s.shard_ordinals().len()
        })
        .collect();
    shards.sort();
    assert_eq!(shards, [1, 2]);
    assert_eq!(unique_candidates(&index, 0), vec![]);
    for (i, f) in fixtures.iter().enumerate().skip(1) {
        assert_eq!(unique_candidates(&index, i), vec![f.reference.id()], "{i}");
    }
}

#[test]
fn a_merge_above_the_segment_cap_is_refused_by_its_measured_bytes() {
    let add = |index: &mut Superindex, i: u64, text: &str| {
        let f = fixture(
            identity(i + 1, u128::from(i)),
            0,
            1,
            vec![file("a.rs", text)],
        );
        index
            .insert(f.reference.id(), Segment::single(f.reader))
            .unwrap();
    };
    let merge_all = |index: &Superindex, inputs: &[Segment]| {
        let merged = (index.merge(inputs, u64::MAX, &Overlap::unlimited(), 1))
            .unwrap()
            .unwrap();
        index.replace(inputs, vec![merged]).unwrap()
    };
    // One segment of 128 shards, and one of a shard with many keys and another shard: merged,
    // the shard with many keys takes a local ordinal of 128, whose postings take more bytes than
    // in its own segment, so the merge exceeds the inputs' estimate.
    let mut index = Superindex::default();
    for i in 0..128 {
        add(&mut index, i, "aaaa");
    }
    index = merge_all(&index, index.segments());
    let mut seed = Seed(67213);
    let text: String = (0..35_000)
        .map(|_| (b'a' + seed.next(26) as u8) as char)
        .collect();
    add(&mut index, 128, &text);
    add(&mut index, 129, "bbbb");
    index = merge_all(&index, &index.segments()[1..]);
    let estimate = index.merge_bytes();
    let inputs = index.segments().to_vec();
    let bytes = (index.merge(&inputs, u64::MAX, &Overlap::unlimited(), 1))
        .unwrap()
        .unwrap()
        .segment()
        .memory_charge_bytes();
    assert!(bytes > estimate, "{bytes} <= {estimate}");
    let capped = |cap: u64| index.merge(&inputs, u64::MAX, &Overlap::limited(u64::MAX, cap), 1);
    assert_eq!(capped(estimate).unwrap_err(), CompactionError::OverCap);
    assert!(capped(bytes).is_ok());
}

#[test]
fn compactions_and_merges_on_several_threads_equal_one_thread() {
    // More segments than a heap merge takes, so ranges sort their pairs; words shared by
    // some shards give lists of every representation.
    let words = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "theta", "kappa",
    ];
    let fixtures: Vec<_> = (0..48u64)
        .map(|i| {
            let mut text = format!("uniq{i:03}zz ");
            for (w, word) in words.iter().enumerate() {
                if i % (w as u64 + 1) == 0 {
                    text.push_str(&format!("{word}{} ", i % 7));
                }
            }
            let mut f = file("src/a.rs", &text);
            f.symbols.push(symbol(
                &f,
                &format!("Sym{i}"),
                corfedo_extract::SymbolType::Function,
                0,
                1,
            ));
            fixture(identity(i + 1, u128::from(i)), 0, 1, vec![f])
        })
        .collect();
    let mut index = Superindex::default();
    for f in &fixtures {
        index
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    for ordinal in [3, 17, 40] {
        index.remove(ordinal).unwrap();
    }
    let one = compacted(&index, 1);
    for threads in [2, 3, 8, 64] {
        let many = compacted(&index, threads);
        assert_eq!(many.slots(), one.slots());
        assert_eq!(many.segments()[0], one.segments()[0], "{threads} threads");
    }
    for inputs in [&index.segments()[..40], &index.segments()[5..12]] {
        let one = index
            .merge(inputs, u64::MAX, &Overlap::unlimited(), 1)
            .unwrap()
            .unwrap();
        for threads in [2, 5, 16] {
            let many = index
                .merge(inputs, u64::MAX, &Overlap::unlimited(), threads)
                .unwrap()
                .unwrap();
            assert_eq!(
                many.segment(),
                one.segment(),
                "{} inputs, {threads} threads",
                inputs.len()
            );
        }
    }
    // A compacted segment merged with new one-shard segments takes the heap path per range.
    let mut grown = one.clone();
    for f in &fixtures[..5] {
        grown
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let segments = grown.segments().to_vec();
    let one = grown
        .merge(&segments, u64::MAX, &Overlap::unlimited(), 1)
        .unwrap()
        .unwrap();
    let many = grown
        .merge(&segments, u64::MAX, &Overlap::unlimited(), 6)
        .unwrap()
        .unwrap();
    assert_eq!(many.segment(), one.segment());
}

#[test]
fn removals_renumber_loaded_shards_and_a_prepared_merge_still_commits() {
    use corfedo_search::registry::*;
    let fixtures = unique_fixtures(140);
    let engine = SearchEngine::new();
    install(&engine, &fixtures, 1);
    let base = engine.registry().snapshot(tenant());
    let kept: BTreeSet<_> = fixtures[..60].iter().map(|f| f.reference.id()).collect();
    let inputs: Vec<_> = base
        .superindex()
        .segments()
        .iter()
        .filter(|s| {
            fixtures[..20].iter().any(|f| {
                base.superindex().slots()[s.shard_ordinals()[0] as usize] == Some(f.reference.id())
            })
        })
        .cloned()
        .collect();
    assert_eq!(inputs.len(), 20);
    let prepared = ShardRegistry::prepare_compaction(
        &base,
        Compaction::Merge(inputs),
        &Overlap::unlimited(),
        2,
    )
    .unwrap()
    .unwrap();
    // Keeping 60 of 140 shards leaves more removed ordinals than live ones.
    engine
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            fixtures[..60]
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let renumbered = engine.registry().snapshot(tenant());
    assert_eq!(renumbered.superindex().ordinal_universe(), 60);
    assert_eq!(
        engine
            .registry()
            .commit_compaction(tenant(), prepared)
            .unwrap(),
        Committed::Applied
    );
    let after = engine.registry().snapshot(tenant());
    let index = after.superindex();
    assert_eq!(index.segment_count(), 1 + 40);
    assert_eq!(index.ordinal_universe(), 60);
    for f in &fixtures[..60] {
        let loaded = after.loaded_shard(f.reference.id()).unwrap();
        assert_eq!(
            index.slots()[loaded.ordinal as usize],
            Some(f.reference.id())
        );
    }
    for (i, f) in fixtures.iter().enumerate() {
        let expected: Vec<_> = if kept.contains(&f.reference.id()) {
            vec![f.reference.id()]
        } else {
            vec![]
        };
        assert_eq!(unique_candidates(index, i), expected, "{i}");
        assert_eq!(
            unique_candidates(base.superindex(), i),
            vec![f.reference.id()],
            "base {i}"
        );
    }
}

#[test]
fn a_selection_made_before_a_renumbering_merges_the_current_ordinals() {
    use corfedo_search::registry::*;
    let fixtures = unique_fixtures(140);
    let engine = SearchEngine::new();
    install(&engine, &fixtures, 1);
    let old = engine.registry().snapshot(tenant());
    // Shard 100's one-shard segment, selected with ordinal 100.
    let selected = old
        .superindex()
        .segments()
        .iter()
        .find(|s| {
            old.superindex().slots()[s.shard_ordinals()[0] as usize]
                == Some(fixtures[100].reference.id())
        })
        .cloned()
        .unwrap();
    // Keeping shards 1 and 100 renumbers them to 0 and 1.
    engine
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            [&fixtures[1], &fixtures[100]]
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let base = engine.registry().snapshot(tenant());
    assert_eq!(base.superindex().ordinal_universe(), 2);
    let prepared = ShardRegistry::prepare_compaction(
        &base,
        Compaction::Rewrite(selected),
        &Overlap::unlimited(),
        1,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        engine
            .registry()
            .commit_compaction(tenant(), prepared)
            .unwrap(),
        Committed::Applied
    );
    let index = engine.registry().snapshot(tenant()).superindex().clone();
    assert_eq!(index.segment_count(), 2);
    for i in [1, 100] {
        assert_eq!(
            unique_candidates(&index, i),
            vec![fixtures[i].reference.id()],
            "{i}"
        );
    }
}

#[test]
fn a_rewrite_beyond_the_overlap_pool_is_split_and_its_parts_share_one_reservation() {
    // A segment of enough shards that a part's scratch shrinks with its shards.
    let mut index = Superindex::default();
    for f in unique_fixtures(256) {
        index
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let inputs = index.segments().to_vec();
    let merged = (index.merge(&inputs, u64::MAX, &Overlap::unlimited(), 1))
        .unwrap()
        .unwrap();
    let index = index.replace(&inputs, vec![merged]).unwrap();
    let segment = index.segments()[0].clone();
    // An overlap limit just below what a rewrite of the whole segment reserves.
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
    // Each part is reserved beside the parts built before it, and the compaction holds the
    // larger of its new segments and the bytes the segment takes in the pool once replaced.
    let pool = MemoryBudget::new(low - 1);
    let parts = (index.rewrite(&segment, &Overlap::new(pool.clone(), u64::MAX), 1)).unwrap();
    assert!(parts.len() >= 2, "{}", parts.len());
    let built: u64 = parts
        .iter()
        .map(|m| m.segment().memory_charge_bytes())
        .sum();
    assert_eq!(pool.usage().used, built.max(segment.memory_charge_bytes()));
    assert!(pool.usage().peak < low);
    drop(parts);
    assert_eq!(pool.usage().used, 0);
    // The same limit without a budget splits the same way.
    let unmetered = index.rewrite(&segment, &Overlap::limited(low - 1, u64::MAX), 1);
    assert!(unmetered.unwrap().len() >= 2);
}
