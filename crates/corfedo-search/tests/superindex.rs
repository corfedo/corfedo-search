mod common;
use common::*;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::{SearchEngine, plan::QueryPlan, superindex::*};
use corfedo_shard::FileInput;
use std::collections::BTreeSet;
#[test]
fn a_removed_shards_segment_is_dropped_and_old_snapshots_keep_their_ordinals() {
    let a = fixture(identity(1, 1), 0, 1, vec![file("a.rs", "alpha")]);
    let b = fixture(identity(2, 2), 0, 1, vec![file("b.rs", "beta")]);
    let mut index = Superindex::default();
    let ao = index
        .insert(a.reference.id(), Segment::single(a.reader.clone()))
        .unwrap();
    let bo = index
        .insert(b.reference.id(), Segment::single(b.reader.clone()))
        .unwrap();
    let old = index.clone();
    index.remove(ao).unwrap();
    assert_eq!(index.segment_count(), 1);
    assert_eq!(old.segment_count(), 2);
    assert!(index.has_removed_ordinals());
    let mut compact = compacted(&index, 1);
    assert_eq!(compact.segment_count(), 1);
    assert_eq!(compact.segments()[0].shard_ordinals(), [bo]);
    assert_eq!(compact.slots(), [None, Some(b.reference.id())]);
    compact.remove(bo).unwrap();
    assert!(compact.is_empty());
    assert_eq!(compact.segment_count(), 0);
    assert_eq!(old.slots()[ao as usize], Some(a.reference.id()));
    assert_eq!(old.slots()[bo as usize], Some(b.reference.id()));
}

#[test]
fn absent_keys_prune_and_reinstall_has_one_live_ordinal() {
    let f = fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", "alpha")]);
    let mut index = Superindex::default();
    let first = index
        .insert(f.reference.id(), Segment::single(f.reader.clone()))
        .unwrap();
    let plan = QueryPlan::new(literal_query("unfindable")).unwrap();
    let mut meter =
        WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
    assert!(
        !plan
            .candidate_shards(&index, &mut meter)
            .unwrap()
            .contains(first)
    );
    index.remove(first).unwrap();
    let next = index
        .insert(f.reference.id(), Segment::single(f.reader.clone()))
        .unwrap();
    assert!(next > first);
    assert_eq!(index.len(), 1);
    assert_eq!(index.segment_count(), 1);
    assert!(
        !plan
            .candidate_shards(&index, &mut meter)
            .unwrap()
            .contains(next)
    );
    let compact = compacted(&index, 1);
    assert_eq!(compact.segment_count(), 1);
    assert!(
        !plan
            .candidate_shards(&compact, &mut meter)
            .unwrap()
            .contains(next)
    );
    index.remove(next).unwrap();
    assert!(index.is_empty());
}

#[test]
fn pruning_preserves_or_across_content_and_symbol_families() {
    let e = small();
    let p = run(
        &e,
        SearchAst::Or(vec![
            SearchAst::Literal {
                text: "missing".into(),
                field: None,
                case_mode: CaseMode::Yes,
            },
            SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Contains {
                text: "Alpha".into(),
                case_mode: corfedo_query::CaseMode::Yes,
            })),
        ]),
    );
    assert_eq!(p.matched(), 1);
    let p = run(
        &e,
        SearchAst::Literal {
            text: "totallyabsent".into(),
            field: None,
            case_mode: CaseMode::Yes,
        },
    );
    assert_eq!(p.shards_pruned, 2);
    assert_eq!(p.matched(), 0);
    e.registry().compact(tenant()).unwrap();
    assert_eq!(run(&e, literal_query("café")).matched(), 1);
}

#[test]
fn trigram_families_prune_absence_without_losing_unicode_recall() {
    let e = small();
    assert_eq!(run(&e, literal_query("absentword")).shards_pruned, 2);
    assert_eq!(
        run(
            &e,
            SearchAst::And(vec![literal_query("café"), literal_query("HTTPClient")])
        )
        .matched(),
        1
    );
    assert_eq!(
        run(
            &e,
            SearchAst::Literal {
                text: "snake_case".into(),
                field: Some(Field::Content),
                case_mode: corfedo_query::CaseMode::No
            }
        )
        .matched(),
        1
    );
    let p = run(
        &e,
        SearchAst::Literal {
            text: "absentword".into(),
            field: Some(Field::SymbolName),
            case_mode: corfedo_query::CaseMode::No,
        },
    );
    assert_eq!(p.shards_pruned, 2);
}

#[test]
fn regex_alternative_evidence_and_symbol_families_are_conservative() {
    let e = small();
    for pattern in ["Alph[a]|never", "Alpha|never", "never|A", "never|.*"] {
        let p = run(
            &e,
            SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Regex {
                pattern: pattern.into(),
                case_mode: corfedo_query::CaseMode::Yes,
            })),
        );
        assert!(p.next.is_none());
        assert_eq!(p.matched(), 1);
    }
    let p = run(
        &e,
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Regex {
            pattern: "totallyabsent".into(),
            case_mode: corfedo_query::CaseMode::Yes,
        })),
    );
    assert_eq!(p.shards_pruned, 2);
}

#[test]
fn segments_track_folded_bytes_without_tokenization() {
    let f = fixture(identity(1, 1), 0, 1, vec![file("a.rs", "café HTTPClient")]);
    let segment = Segment::single(f.reader.clone());
    assert!(segment.memory_charge_bytes() < 64 * 1024);
    let mut index = Superindex::default();
    let ordinal = index.insert(f.reference.id(), segment).unwrap();
    let mut meter =
        WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
    assert!(
        QueryPlan::new(literal_query("HTTPClient"))
            .unwrap()
            .candidate_shards(&index, &mut meter)
            .unwrap()
            .contains(ordinal)
    );
    assert!(
        !QueryPlan::new(literal_query("cafe"))
            .unwrap()
            .candidate_shards(&index, &mut meter)
            .unwrap()
            .contains(ordinal)
    );
}

#[test]
fn loaded_ordinals_and_results_follow_install_remove_reinstall_and_compaction() {
    let engine = corfedo_search::SearchEngine::new();
    let fixtures = [
        fixture(identity(1, 1), 0, 1, vec![file("a.rs", "alpha")]),
        fixture(identity(2, 2), 0, 1, vec![file("b.rs", "beta")]),
    ];
    install(&engine, &fixtures, 1);
    let first = engine.registry().snapshot(tenant());
    let old_ordinal = first
        .loaded_shard(fixtures[0].reference.id())
        .unwrap()
        .ordinal;
    let assert_snapshot = |snapshot: &corfedo_search::registry::SearchSnapshot| {
        for shards in snapshot.active().map(|(_, shards)| shards) {
            for shard in shards {
                assert_eq!(
                    snapshot.superindex().slots()[shard.ordinal as usize],
                    Some(shard.reference().id())
                );
                assert_eq!(
                    snapshot
                        .loaded_shard(shard.reference().id())
                        .unwrap()
                        .ordinal,
                    shard.ordinal
                );
            }
        }
    };
    assert_snapshot(&first);
    let tokens = engine
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            vec![corfedo_search::registry::Placement {
                artifact: fixtures[1].reference.clone(),
                assignment_revision: AssignmentRevision::new(2).unwrap(),
            }],
        )
        .unwrap();
    assert!(!tokens.is_empty());
    assert!(
        engine
            .registry()
            .snapshot(tenant())
            .loaded_shard(fixtures[0].reference.id())
            .is_none()
    );
    install(&engine, &fixtures, 3);
    let before = engine.registry().snapshot(tenant());
    assert_snapshot(&before);
    assert!(
        before
            .loaded_shard(fixtures[0].reference.id())
            .unwrap()
            .ordinal
            > old_ordinal
    );
    assert_eq!(before.superindex().len(), 2);
    let expected = paths(&run(&engine, literal_query("alpha")));
    engine.registry().compact(tenant()).unwrap();
    let after = engine.registry().snapshot(tenant());
    assert_snapshot(&after);
    assert_eq!(after.superindex().segment_count(), 1);
    // A compaction keeps the ordinals.
    assert_eq!(after.superindex().slots(), before.superindex().slots());
    for f in &fixtures {
        assert!(std::sync::Arc::ptr_eq(
            &before.loaded_shard(f.reference.id()).unwrap().reader,
            &after.loaded_shard(f.reference.id()).unwrap().reader
        ));
    }
    assert_eq!(paths(&run(&engine, literal_query("alpha"))), expected);
    assert_snapshot(&first);
    assert_snapshot(&before);
    let plan = QueryPlan::new(literal_query("alpha")).unwrap();
    for snapshot in [&first, &before, &after] {
        let mut meter =
            WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
        let set = plan
            .candidate_shards(snapshot.superindex(), &mut meter)
            .unwrap();
        assert!(
            set.contains(
                snapshot
                    .loaded_shard(fixtures[0].reference.id())
                    .unwrap()
                    .ordinal
            )
        );
        assert!(
            !set.contains(
                snapshot
                    .loaded_shard(fixtures[1].reference.id())
                    .unwrap()
                    .ordinal
            )
        );
    }
}

#[test]
fn every_list_is_stored_so_compacted_segments_prune_exactly() {
    let fixtures: Vec<_> = (0..5)
        .map(|i| {
            let text = if i < 3 { "aaaa abc" } else { "cccc xabc" };
            fixture(identity(i + 1, i as u128), 0, 1, vec![file("a.rs", text)])
        })
        .collect();
    let mut index = Superindex::default();
    for f in &fixtures {
        index
            .insert(f.reference.id(), Segment::single(f.reader.clone()))
            .unwrap();
    }
    let compact = compacted(&index, 1);
    assert_eq!(compact.segment_count(), 1);
    let shards = |text: &str| {
        let mut meter =
            WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
        let set = QueryPlan::new(literal_query(text))
            .unwrap()
            .candidate_shards(&compact, &mut meter)
            .unwrap();
        (0..5).filter(|o| set.contains(*o)).count()
    };
    // Three of five shards hold `aaaa`: the stored list prunes the other two.
    assert_eq!(shards("aaaa"), 3);
    assert_eq!(shards("cccc"), 2);
    // `abc` ends every file: tail lists. `xab` continues into a quadgram range.
    assert_eq!(shards("abc"), 5);
    assert_eq!(shards("xab"), 2);
    assert_eq!(shards("zzz"), 0);
}

fn random(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    *seed >> 32
}

fn oracle(ast: &SearchAst, content: &str, name: &str) -> bool {
    match ast {
        SearchAst::Literal { text, field, .. } => {
            if *field == Some(Field::SymbolName) {
                name.contains(text)
            } else {
                content.contains(text)
            }
        }
        SearchAst::And(v) => v.iter().all(|a| oracle(a, content, name)),
        SearchAst::Or(v) => v.iter().any(|a| oracle(a, content, name)),
        SearchAst::Not(a) => !oracle(a, content, name),
        _ => unreachable!(),
    }
}

#[test]
fn random_boolean_trees_and_both_families_match_full_scan_before_and_after_compaction() {
    let mut seed = 47;
    let corpora: Vec<_> = (0..12)
        .map(|_| {
            let content = (0..6)
                .filter_map(|_| {
                    if random(&mut seed).is_multiple_of(3) {
                        None
                    } else {
                        Some(["alpha", "beta", "gamma"][(random(&mut seed) % 3) as usize])
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let name = ["Alpha", "Beta", "Gamma"][(random(&mut seed) % 3) as usize];
            (content, name)
        })
        .collect();
    let engine = corfedo_search::SearchEngine::new();
    let fixtures: Vec<_> = corpora
        .iter()
        .enumerate()
        .map(|(i, (content, name))| {
            let mut f = file("a.rs", content);
            f.symbols.push(symbol(
                &f,
                name,
                corfedo_extract::SymbolType::Function,
                0,
                content.len() as u32,
            ));
            fixture(identity(i as u64 + 1, i as u128), 0, 1, vec![f])
        })
        .collect();
    install(&engine, &fixtures, 1);
    let leaves = [
        (None, "alpha"),
        (None, "beta"),
        (None, "gamma"),
        (Some(Field::SymbolName), "Alpha"),
        (Some(Field::SymbolName), "Beta"),
        (Some(Field::SymbolName), "Gamma"),
    ];
    let mut queries = Vec::new();
    for _ in 0..100 {
        let mut leaf = || {
            let (field, text) = leaves[(random(&mut seed) % 6) as usize];
            SearchAst::Literal {
                text: text.into(),
                field,
                case_mode: CaseMode::Yes,
            }
        };
        queries.push(SearchAst::And(vec![
            SearchAst::Or(vec![leaf(), leaf()]),
            SearchAst::Not(Box::new(leaf())),
        ]));
    }
    for compact in [false, true] {
        if compact {
            engine.registry().compact(tenant()).unwrap();
        }
        let snapshot = engine.registry().snapshot(tenant());
        for query in &queries {
            let expected: BTreeSet<_> = corpora
                .iter()
                .enumerate()
                .filter(|(_, (content, name))| oracle(query, content, name))
                .map(|(i, _)| repo(i as u64 + 1))
                .collect();
            let plan = QueryPlan::new(query.clone()).unwrap();
            let mut meter =
                WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
            let set = plan
                .candidate_shards(snapshot.superindex(), &mut meter)
                .unwrap();
            for f in &fixtures {
                if expected.contains(&f.reference.content().repository_id) {
                    assert!(set.contains(snapshot.loaded_shard(f.reference.id()).unwrap().ordinal));
                }
            }
            let mut req = request(&engine, query.clone());
            req.scope = scope(&(1..=12).collect::<Vec<_>>());
            req.options.result_type = corfedo_search::ResultType::FileName;
            let page = engine
                .search(None, req, WorkCancellation::default())
                .unwrap();
            assert!(page.execution.complete());
            let actual: BTreeSet<_> = files(&page)
                .iter()
                .map(|f| f.rank.identity.file.repository_id)
                .collect();
            assert_eq!(actual, expected, "{query:?}, compact={compact}");
        }
    }
}

#[test]
fn exhaustion_in_superindex_stops_before_any_shard_is_examined() {
    let engine = small();
    let mut req = request(&engine, literal_query("HTTPClient"));
    let plan = QueryPlan::new(literal_query("HTTPClient")).unwrap();
    req.budget.max_work_units = plan.preparation_units() + 128 + 2;
    // The scan never started, so no continuation can advance.
    let Err(corfedo_search::SearchError::NoProgress(stop)) =
        engine.search(None, req, WorkCancellation::default())
    else {
        panic!("no progress")
    };
    assert_eq!(stop.reason, PartialReason::WorkLimit);
    assert!(
        stop.execution
            .partial_reasons
            .contains(&PartialReason::WorkLimit)
    );
    assert_eq!(stop.execution.artifacts_examined, 0);
    assert_eq!(stop.shards_pruned, 0);
}

/// The artifacts whose shards `index` may match for `uniq{i}zz`.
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
    let merged_payload = index.segments()[0].payload().clone();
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
        .find(|s| s.same_payload(&old.segments()[0]))
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(segment.payload(), &merged_payload));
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
fn limited(limit: u64) -> Overlap {
    Overlap {
        budget: None,
        limit,
    }
}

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
        index.merge(&inputs, bytes, &limited(bytes), 1).unwrap_err(),
        CompactionError::OverReserve
    );
    assert!(
        index
            .merge(&inputs, bytes, &Overlap::unlimited(), 1)
            .is_ok()
    );
}

#[test]
fn a_refused_rewrite_falls_back_to_one_shard_segments() {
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
    let base = registry.snapshot(tenant());
    let inputs: Vec<_> = base
        .superindex()
        .segments()
        .iter()
        .filter(|s| (0..3).any(|i| s.shard_ordinals() == [ordinal(i)]))
        .cloned()
        .collect();
    let merged = ShardRegistry::prepare_compaction(
        &base,
        Compaction::Merge(inputs),
        &Overlap::unlimited(),
        1,
    )
    .unwrap()
    .unwrap();
    assert!(registry.commit_compaction(tenant(), merged).unwrap());
    // Shard 0 leaves the merged segment; a reserve that the one-shard segments of shards 1 and 2
    // fit but the rewrite's scratch does not.
    place(2, &[1, 2, 3]);
    let base = registry.snapshot(tenant());
    let index = base.superindex();
    let partial = index
        .segments()
        .iter()
        .find(|s| index.live_shards(s) < s.shard_ordinals().len())
        .unwrap()
        .clone();
    assert_eq!(index.live_shards(&partial), 2);
    let singles: u64 = [1, 2]
        .iter()
        .map(|&i| Segment::single(fixtures[i].reader.clone()).memory_charge_bytes() + 128)
        .sum::<u64>()
        + [1, 2]
            .iter()
            .map(|&i| fixtures[i].reader.one_shard_key_list_bytes())
            .max()
            .unwrap();
    // The reservation also covers the replaced segment, which takes the overlap pool once
    // replaced.
    let reserve = singles.max(partial.memory_charge_bytes());
    let prepared = ShardRegistry::prepare_compaction(
        &base,
        Compaction::Rewrite(partial),
        &limited(reserve),
        1,
    )
    .unwrap()
    .unwrap();
    assert!(prepared.fallback());
    assert!(registry.commit_compaction(tenant(), prepared).unwrap());
    let index = registry.snapshot(tenant()).superindex().clone();
    assert_eq!(index.segment_count(), 3);
    assert!(
        index
            .segments()
            .iter()
            .all(|s| s.shard_ordinals().len() == 1)
    );
    let plan = |i: usize| {
        let plan = QueryPlan::new(literal_query(&format!("uniq{i:02}zz"))).unwrap();
        let mut meter =
            WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
        let set = plan.candidate_shards(&index, &mut meter).unwrap();
        (0..index.ordinal_universe())
            .filter(|o| set.contains(*o) && index.slots()[*o as usize].is_some())
            .map(|o| index.slots()[o as usize].unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(plan(0), vec![]);
    for (i, f) in fixtures.iter().enumerate().skip(1) {
        assert_eq!(plan(i), vec![f.reference.id()], "{i}");
    }
}

#[test]
fn language_filters_prune_shards_without_the_language() {
    let engine = SearchEngine::new();
    let label = |mut input: FileInput, language: &str| {
        input.language = language.into();
        input
    };
    install(
        &engine,
        &[
            fixture(
                identity(1, 1),
                0,
                1,
                vec![
                    file("src/a.rs", "shared word\n"),
                    label(file("cmd/b.go", "shared word\n"), "go"),
                ],
            ),
            fixture(
                identity(2, 2),
                0,
                1,
                vec![label(file("app/c.py", "shared word\n"), "Python")],
            ),
        ],
        1,
    );
    let language = |name: &str| SearchAst::Filter(FilterAst::Language(name.into()));
    let shared = || literal_query("shared");
    let p = run(&engine, SearchAst::And(vec![language("go"), shared()]));
    assert_eq!((p.shards_pruned, p.matched()), (1, 1));
    // Labels match up to ASCII case.
    let p = run(&engine, SearchAst::And(vec![language("python"), shared()]));
    assert_eq!((p.shards_pruned, p.matched()), (1, 1));
    let p = run(&engine, language("kotlin"));
    assert_eq!((p.shards_pruned, p.matched()), (2, 0));
    let p = run(
        &engine,
        SearchAst::Or(vec![language("go"), language("python")]),
    );
    assert_eq!((p.shards_pruned, p.matched()), (0, 2));
    let p = run(
        &engine,
        SearchAst::And(vec![SearchAst::Not(Box::new(language("go"))), shared()]),
    );
    assert_eq!((p.shards_pruned, p.matched()), (0, 2));
    engine.registry().compact(tenant()).unwrap();
    let p = run(&engine, SearchAst::And(vec![language("go"), shared()]));
    assert_eq!((p.shards_pruned, p.matched()), (1, 1));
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
    assert!(
        engine
            .registry()
            .commit_compaction(tenant(), prepared)
            .unwrap()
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
    assert!(
        engine
            .registry()
            .commit_compaction(tenant(), prepared)
            .unwrap()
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
