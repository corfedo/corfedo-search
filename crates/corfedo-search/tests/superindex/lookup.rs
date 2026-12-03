//! Query lookups over superindex segments, before and after compactions.
use crate::common::*;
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
