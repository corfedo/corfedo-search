use super::support::*;
use corfedo_model::*;
use corfedo_query::{CaseMode, FilterAst, SearchAst};
use corfedo_search::QueryInput;
use corfedo_search::*;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[test]
fn a_tally_counts_the_files_a_search_returns() {
    let engine = corpus();
    let workers = pool(4);
    let mut skipped = 0;
    for query in queries() {
        let all = expected(&engine, &query);
        assert!(!all.files.is_empty(), "{query:?}");
        let expected = window(&all.files, None, None);
        for workers in [None, Some(&workers)] {
            let step = tally(&engine, &tally_request(&engine, query.clone()), workers).unwrap();
            assert_eq!(Counts::of(&step), expected, "{query:?}");
            assert_eq!(step.next, None);
            skipped += usize::from(
                step.execution
                    .partial_reasons
                    .contains(&PartialReason::FilePolicySkip),
            );
            assert!(
                step.execution
                    .partial_reasons
                    .iter()
                    .all(|r| *r == PartialReason::FilePolicySkip)
            );
        }
    }
    // The corpus covers several repositories, partitions and languages, the file policy and the
    // superindex.
    let (needles, _) = search_files(
        &engine,
        search_request(&engine, literal_query("needle"), 1000),
    );
    let counts = window(&needles, None, None);
    assert_eq!(counts.repositories.len(), REPOSITORIES as usize);
    assert!(counts.languages.len() >= 5, "{:?}", counts.languages);
    assert!(needles.iter().all(|(_, l)| !l.is_empty()));
    assert!(skipped > 0);
    // The file the policy hides is counted only through its path.
    let huge = |query| {
        let step = tally(&engine, &tally_request(&engine, query), None).unwrap();
        step.languages["rust"]
    };
    assert_eq!(
        huge(SearchAst::Or(vec![
            literal_query("needle"),
            path_contains("huge")
        ])),
        huge(literal_query("needle")) + REPOSITORIES
    );
    let go = tally(
        &engine,
        &tally_request(
            &engine,
            SearchAst::And(vec![literal_query("needle"), language("go")]),
        ),
        None,
    )
    .unwrap();
    assert_eq!(go.languages.keys().collect::<Vec<_>>(), ["go"]);
    let pruned = tally(
        &engine,
        &tally_request(&engine, literal_query("zzzzzz")),
        None,
    )
    .unwrap();
    assert_eq!((pruned.files, pruned.next), (0, None));
    assert_eq!(pruned.shards_pruned, SHARDS);
    assert!(pruned.repositories.is_empty() && pruned.languages.is_empty());
}

/// Units beyond the request's preparation with which every step of the corpus walks progresses,
/// measured: a shard's preparation and the evaluation and count of its costliest candidate.
const SMALL_BUDGET: u64 = 7_000;

#[test]
fn steps_followed_through_next_add_up_to_the_tally_for_every_budget_and_worker_count() {
    let engine = corpus();
    let pools = [pool(2), pool(4), pool(8)];
    let (mut inside, mut worked) = (0, [0; 3]);
    for query in [
        literal_query("needle"),
        regex("need(le|ful)"),
        SearchAst::Or(vec![literal_query("needle"), path_contains("huge")]),
    ] {
        let all = expected(&engine, &query);
        let expected = window(&all.files, None, None);
        let preparation = preparation(&query);
        for extra in [SMALL_BUDGET, 8_000, 10_000, 15_000, 30_000, 80_000] {
            let units = preparation + extra;
            let mut request = tally_request(&engine, query.clone());
            request.budget = budget(units);
            let single =
                follow(&engine, request.clone(), None, &all).expect("every step progresses");
            assert_eq!(single.counts, expected, "{query:?} {units}");
            inside += single.inside;
            for (n, pool) in pools.iter().enumerate() {
                let parallel = follow(&engine, request.clone(), Some(pool), &all)
                    .expect("every step progresses");
                assert_eq!(parallel.counts, expected, "{query:?} {units} {n}");
                inside += parallel.inside;
                worked[n] +=
                    usize::from(parallel.units != single.units || parallel.steps != single.steps);
            }
        }
    }
    assert!(inside > 100, "{inside}");
    assert!(worked.iter().all(|n| *n > 0), "{worked:?}");
}

#[test]
fn next_skips_a_shard_end_continues_after_a_position_and_past_the_scope() {
    let engine = corpus();
    let query = literal_query("needle");
    let all = expected(&engine, &query);
    let step = |after: Option<FilePosition>| {
        let mut request = tally_request(&engine, query.clone());
        request.after = after;
        let step = tally(&engine, &request, None).unwrap();
        check_step(&request, &step, &all);
        assert_eq!(step.next, None);
        step
    };
    let everything = step(None);
    assert_eq!(everything.execution.artifacts_examined, SHARDS);
    // A shard-end position skips its shard without preparing it.
    let after_end = step(Some(position(1, 1, u32::MAX)));
    assert_eq!(after_end.execution.artifacts_examined, SHARDS - 2);
    // Inside a shard the walk continues from the ordinal after the position.
    let (inside, _) = all
        .files
        .iter()
        .find(|(p, _)| p.repository_id == repo(2))
        .unwrap();
    let from_inside = step(Some(*inside));
    assert_eq!(
        from_inside.files,
        all.files.iter().filter(|(p, _)| p > inside).count() as u64
    );
    // A position whose shard is not in scope continues after it: repository 2 has three
    // partitions, so partition 7 lies between its last shard and repository 3.
    let between = step(Some(position(2, 7, 0)));
    assert_eq!(between.repositories.keys().next(), Some(&repo(3)));
    assert_eq!(
        Counts::of(&between),
        Counts::of(&step(Some(position(2, 2, u32::MAX))))
    );
    // A position after every shard ends the tally with nothing counted.
    let after_all = step(Some(position(99, 0, 0)));
    assert_eq!(after_all.files, 0);
    assert!(after_all.repositories.is_empty() && after_all.languages.is_empty());
    assert_eq!(after_all.execution.artifacts_examined, 0);
    // A repository removed from the scope: a position in it continues after it.
    let mut request = tally_request(&engine, query.clone());
    request.scope = scope(&[1, 3, 4, 5]);
    request.builds.retain(|b| b.repository_id != repo(2));
    request.after = Some(*inside);
    let without = tally(&engine, &request, None).unwrap();
    let rest = Expected {
        files: all
            .files
            .iter()
            .filter(|(p, _)| p.repository_id != repo(2))
            .cloned()
            .collect(),
        skipped: all
            .skipped
            .iter()
            .filter(|p| p.repository_id != repo(2))
            .copied()
            .collect(),
    };
    check_step(&request, &without, &rest);
    assert_eq!(without.repositories.keys().next(), Some(&repo(3)));
}

#[test]
fn tally_keys_and_search_keys_reject_each_other() {
    let positions = [
        position(1, 0, 0),
        position(1, 0, 1),
        position(1, 1, 0),
        position(2, 0, u32::MAX),
        position(256, 300, 70_000),
        position(u64::MAX, u32::MAX, u32::MAX),
    ];
    let mut keys: Vec<_> = positions.iter().map(order::tally).collect();
    keys.sort();
    assert_eq!(
        keys.iter()
            .map(|k| order::parse_tally(k).unwrap())
            .collect::<Vec<_>>(),
        positions
    );
    let file = positions[4];
    let tally = order::tally(&file);
    // A tally key is no search key.
    assert_eq!(order::parse_ranked(order::FILE_MATCH, &tally), None);
    assert_eq!(order::parse_ranked(order::FILE_NAME, &tally), None);
    assert_eq!(order::parse_repository(&tally), None);
    assert_eq!(order::parse_usage(&tally), None);
    // No search key is a tally key, the usage key of the same position included.
    let ranked = RankKey::new(0, 0, HitIdentity { file });
    for key in [
        order::ranked(order::FILE_MATCH, &ranked),
        order::ranked(order::FILE_NAME, &ranked),
        order::repository(&RepositoryRank {
            relevance: 0,
            identity: file.repository_id,
        }),
        order::ranked(order::FILE_MATCH, &RankKey::new(5, 0, HitIdentity { file })),
        order::usage(&file),
        order::symbol(&SymbolRank {
            relevance: 0,
            identity: SymbolIdentity { file, ordinal: 1 },
        }),
    ] {
        assert_eq!(order::parse_tally(&key), None, "{key:?}");
    }
    assert_eq!(order::parse_tally(&tally[..tally.len() - 1]), None);
}

#[test]
fn a_step_that_cannot_pass_its_position_returns_no_progress() {
    let engine = corpus();
    let query = literal_query("needle");
    let preparation = preparation(&query);
    // Enough to prepare the request, not to deal with a candidate.
    for after in [None, Some(position(2, 1, 3))] {
        let mut request = tally_request(&engine, query.clone());
        request.after = after;
        request.budget = budget(preparation + 10 * 64 + 20);
        let Err(SearchError::NoProgress(stop)) = tally(&engine, &request, None) else {
            panic!("no progress")
        };
        assert_eq!(stop.reason, PartialReason::WorkLimit);
        assert!(stop.execution.work_units <= request.budget.max_work_units);
        assert!(matches!(
            tally(&engine, &request, Some(&pool(4))),
            Err(SearchError::NoProgress(_))
        ));
    }
}

#[test]
fn a_tally_costs_less_than_paging_and_charges_its_aggregation() {
    let engine = corpus();
    for query in queries() {
        let tallied = tally(&engine, &tally_request(&engine, query.clone()), None).unwrap();
        for page_size in [20, 1000] {
            let (_, paging) =
                search_files(&engine, search_request(&engine, query.clone(), page_size));
            // Paging scores the candidates of every shard on each selection pass, and renders and
            // writes every hit.
            assert!(
                tallied.execution.work_units < paging,
                "{query:?} {page_size}: {} against {paging}",
                tallied.execution.work_units
            );
        }
    }
    // Two queries that do the same work over the shards and per candidate (a negated extension
    // leaf removes no candidate, and an exact extension leaf reads the file's extension whatever
    // it compares it with), one counting every file and the other every file but the Rust ones,
    // which are the `.rs` files: the difference is exactly the aggregation of the Rust files, a
    // unit per file, their language entries and the repository entries of the shards holding
    // only Rust files.
    let extension = |text: &str| SearchAst::Literal {
        text: text.into(),
        field: Some(corfedo_query::Field::Extension),
        case_mode: CaseMode::No,
    };
    let every = SearchAst::And(vec![SearchAst::MatchAll, not(extension("zz"))]);
    let others = SearchAst::And(vec![SearchAst::MatchAll, not(extension("rs"))]);
    let every = tally(&engine, &tally_request(&engine, every), None).unwrap();
    let others = tally(&engine, &tally_request(&engine, others), None).unwrap();
    assert_eq!(every.files, SHARDS * 40 + REPOSITORIES);
    let snapshot = engine.registry().snapshot(tenant());
    let (mut rust, mut entries) = (0, 0);
    for shard in snapshot.active().flat_map(|(_, shards)| shards.iter()) {
        let reader = &shard.reader;
        let in_rust = (0..reader.file_count())
            .filter(|i| reader.file(*i).language() == "rust")
            .count() as u64;
        rust += in_rust;
        if in_rust > 0 {
            entries += TALLY_ENTRY_UNITS + "rust".len() as u64;
        }
        if in_rust == u64::from(reader.file_count()) {
            entries += TALLY_ENTRY_UNITS;
        }
    }
    assert!(rust > 0 && entries > 0);
    assert_eq!(every.files - others.files, rust);
    assert_eq!(
        every.execution.work_units - others.execution.work_units,
        rust * TALLY_FILE_UNITS + entries
    );
}

#[test]
fn a_step_reports_the_skip_of_a_file_only_when_it_counts_up_to_it() {
    let engine = corpus();
    let query = SearchAst::Or(vec![literal_query("needle"), literal_query("needful")]);
    let all = expected(&engine, &query);
    assert_eq!(all.skipped.len(), REPOSITORIES as usize);
    // The step stops in the evaluation of the oversized file of repository 2, the first
    // candidate after `next`, so it reports no skip; the step from `next` does.
    let mut request = tally_request(&engine, query.clone());
    request.after = Some(position(1, 1, 39));
    request.budget = budget(2_530);
    let step = tally(&engine, &request, None).unwrap();
    check_step(&request, &step, &all);
    assert_eq!(step.next, Some(position(1, 1, u32::MAX)));
    assert_eq!(step.execution.partial_reasons, [PartialReason::WorkLimit]);
    request.after = step.next;
    request.budget = budget(UNBOUNDED);
    let rest = tally(&engine, &request, None).unwrap();
    check_step(&request, &rest, &all);
    assert!(
        rest.execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip)
    );
    // Every budget from every position: the steps that stop at an oversized file, before or in
    // its evaluation, report no skip of it.
    let workers = pool(4);
    let mut positions: Vec<Option<FilePosition>> = vec![None];
    positions.extend(all.files.iter().step_by(13).map(|(p, _)| Some(*p)));
    positions.extend(all.skipped.iter().map(|p| {
        Some(FilePosition {
            file_ordinal: p.file_ordinal + 1,
            ..*p
        })
    }));
    positions.push(Some(position(1, 1, 39)));
    let preparation = preparation(&query);
    let (mut steps, mut at_oversized) = (0, 0);
    // About 12,000 steps; one in thirty stops at an oversized file.
    for extra in (0..5_000).step_by(4) {
        for after in &positions {
            let mut request = tally_request(&engine, query.clone());
            request.budget = budget(preparation + extra);
            request.after = *after;
            for workers in [None, Some(&workers)] {
                let Ok(step) = tally(&engine, &request, workers) else {
                    continue;
                };
                check_step(&request, &step, &all);
                steps += 1;
                // The step ends at the end of the shard before an oversized file, the first file
                // of its repository's first shard.
                at_oversized += usize::from(step.next.is_some_and(|n| {
                    n.file_ordinal == u32::MAX
                        && n.partition == partitions(n.repository_id.get()) - 1
                        && all.skipped.iter().any(|p| {
                            p.file_ordinal == 0
                                && p.repository_id.get() == n.repository_id.get() + 1
                        })
                }));
            }
        }
    }
    assert!(
        steps > 10_000 && at_oversized > 100,
        "{steps} {at_oversized}"
    );
}

#[test]
fn a_prepared_query_tallies_like_its_raw_query() {
    let engine = corpus();
    for (n, query) in queries().into_iter().enumerate() {
        let raw = tally_request(&engine, query.clone());
        let mut prepared = raw.clone();
        prepared.query = QueryInput::Prepared(corfedo_query::PreparedQuery::new(query).unwrap());
        for budget_units in [UNBOUNDED, 6_000 + 300_000 * (n as u64 % 2)] {
            let (mut raw, mut prepared) = (raw.clone(), prepared.clone());
            raw.budget = budget(budget_units);
            prepared.budget = budget(budget_units);
            let (a, b) = (tally(&engine, &raw, None), tally(&engine, &prepared, None));
            match (a, b) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "{n}"),
                (Err(SearchError::NoProgress(a)), Err(SearchError::NoProgress(b))) => {
                    assert_eq!(a, b, "{n}")
                }
                (a, b) => panic!("{n}: {a:?} against {b:?}"),
            }
        }
    }
}

#[test]
fn a_file_policy_a_search_rejects_is_rejected() {
    let engine = corpus();
    for max_file_bytes in [0, corfedo_shard::MAX_FILE_CONTENT_BYTES + 1] {
        let mut search = search_request(&engine, literal_query("needle"), 10);
        search.options.max_file_bytes = max_file_bytes;
        assert!(matches!(
            engine.search(None, search, Cancellation::default()),
            Err(SearchError::Invalid(_))
        ));
        let mut request = tally_request(&engine, literal_query("needle"));
        request.max_file_bytes = max_file_bytes;
        assert!(matches!(
            tally(&engine, &request, None),
            Err(SearchError::Invalid(_))
        ));
    }
    let mut request = tally_request(&engine, literal_query("needle"));
    request.max_file_bytes = corfedo_shard::MAX_FILE_CONTENT_BYTES;
    assert!(tally(&engine, &request, None).is_ok());
}

#[test]
fn symbol_leaves_count_the_files_a_search_returns() {
    use corfedo_extract::SymbolType;
    let engine = SearchEngine::new();
    let mut fixtures = vec![];
    for repository in 1..=3u64 {
        for partition in 0..2u32 {
            let files: Vec<_> = (0..12)
                .map(|i| {
                    let names: &[(&str, SymbolType)] = match (i + repository as usize) % 4 {
                        0 => &[("HttpClient", SymbolType::Class)],
                        1 => &[
                            ("client_new", SymbolType::Function),
                            ("run", SymbolType::Function),
                        ],
                        2 => &[("Server", SymbolType::Class)],
                        _ => &[],
                    };
                    let mut f = declarations(&format!("src/p{partition}/f{i:02}.rs"), names);
                    f.language = ["rust", "go", "python"][i % 3].into();
                    f
                })
                .collect();
            fixtures.push(fixture(
                identity(repository, u128::from(repository)),
                partition,
                2,
                files,
            ));
        }
    }
    install(&engine, &fixtures, 1);
    let symbol = |text: &str| {
        SearchAst::Filter(FilterAst::SymbolName(
            corfedo_query::SymbolNameMatcher::Contains {
                text: text.into(),
                case_mode: CaseMode::No,
            },
        ))
    };
    let queries = [
        symbol("client"),
        SearchAst::Or(vec![symbol("server"), literal_query("HTTPClient")]),
        SearchAst::And(vec![symbol("client"), not(language("go"))]),
        SearchAst::Filter(FilterAst::Symbol {
            name: corfedo_query::SymbolNameMatcher::Contains {
                text: "client".into(),
                case_mode: CaseMode::No,
            },
            kinds: corfedo_query::SymbolKinds::NONE.with(corfedo_query::SymbolKind::Class),
        }),
    ];
    for query in queries {
        let mut search = SearchRequest::new(scope(&[1, 2, 3]), query.clone());
        search.builds = builds(&engine);
        search.options.page_size = MAX_PAGE_SIZE;
        let (files, _) = search_files(&engine, search);
        assert!(!files.is_empty(), "{query:?}");
        let request = unbounded_request(&engine, &[1, 2, 3], query);
        let all = Expected {
            files,
            skipped: vec![],
        };
        for workers in [None, Some(&pool(4))] {
            let step = tally(&engine, &request, workers).unwrap();
            check_step(&request, &step, &all);
            assert_eq!(step.next, None);
        }
    }
}

#[test]
fn pruned_shards_are_skipped_and_a_position_in_one_continues_after_it() {
    // Four shards; only the second and fourth hold `zebra`.
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = (0..4u32)
        .map(|partition| {
            let files = (0..10)
                .map(|i| {
                    let body = if partition % 2 == 1 && i % 3 == 0 {
                        "a zebra\n"
                    } else {
                        "a horse\n"
                    };
                    file(&format!("p{partition}/f{i:02}.rs"), body)
                })
                .collect();
            fixture(identity(1, 1), partition, 4, files)
        })
        .collect();
    install(&engine, &fixtures, 1);
    let query = literal_query("zebra");
    let mut search = SearchRequest::new(scope(&[1]), query.clone());
    search.builds = builds(&engine);
    search.options.page_size = MAX_PAGE_SIZE;
    let all = Expected {
        files: search_files(&engine, search).0,
        skipped: vec![],
    };
    assert_eq!(all.files.len(), 8);
    let mut request = unbounded_request(&engine, &[1], query);
    for after in [
        None,
        Some(position(1, 0, 4)),
        Some(position(1, 2, u32::MAX)),
        Some(position(1, 1, 3)),
        Some(position(1, 2, 0)),
        Some(position(1, 3, 6)),
    ] {
        request.after = after;
        let step = tally(&engine, &request, None).unwrap();
        check_step(&request, &step, &all);
        assert_eq!(step.next, None);
        assert_eq!(step.shards_pruned, 2, "{after:?}");
        // Only kept shards after the position are prepared.
        let kept = [1u32, 3]
            .into_iter()
            .filter(|p| after.is_none_or(|a| (a.partition, a.file_ordinal) < (*p, u32::MAX)))
            .count() as u64;
        assert_eq!(step.execution.artifacts_examined, kept, "{after:?}");
    }
    // The smallest budget, in steps of 10 units, with which every step progresses: its steps
    // stop inside the kept shards and continue past the pruned ones.
    request.after = Some(position(1, 0, 4));
    let units = (10..20_000)
        .step_by(10)
        .find(|&units| {
            let mut request = request.clone();
            request.budget = budget(units);
            for _ in 0..100 {
                match tally(&engine, &request, None) {
                    Ok(step) if step.next.is_none() => return true,
                    Ok(step) => request.after = step.next,
                    Err(_) => return false,
                }
            }
            false
        })
        .unwrap();
    request.budget = budget(units);
    let walked = follow(&engine, request, None, &all).expect("every step progresses");
    assert!(
        walked.steps > 2 && walked.inside > 0,
        "{} at {units}",
        walked.steps
    );
    assert_eq!(walked.counts.files, 8);
}

#[test]
fn a_tally_of_a_query_with_a_text_node_counts_the_files_a_search_returns() {
    let engine = corpus();
    let workers = pool(4);
    for query in [
        text("needle"),
        SearchAst::And(vec![text("needle"), not(language("rust"))]),
        SearchAst::Or(vec![text("needful"), path_contains("huge")]),
        SearchAst::And(vec![text("needle"), literal_query("skip")]),
        SearchAst::And(vec![text("needle"), not(regex("need(le|ful)"))]),
    ] {
        let (files, _) = search_files(&engine, search_request(&engine, query.clone(), 1000));
        assert!(!files.is_empty(), "{query:?}");
        for workers in [None, Some(&workers)] {
            let step = tally(&engine, &tally_request(&engine, query.clone()), workers).unwrap();
            assert_eq!(Counts::of(&step), window(&files, None, None), "{query:?}");
            assert_eq!(step.next, None);
        }
    }
}

#[test]
fn a_counted_file_of_an_exact_set_costs_one_unit_without_a_check() {
    let engine = corpus();
    // Two steps from positions in the shard with the most counted files prepare the same shards
    // and differ only in the counted files of that shard between the positions, all of one
    // language, so the shard creates the same entries in both: their work differs by the cost
    // of those files alone.
    let difference = |query: SearchAst| {
        let (files, _) = search_files(&engine, search_request(&engine, query.clone(), 1000));
        let mut shards: BTreeMap<(RepositoryId, u32), Vec<FilePosition>> = BTreeMap::new();
        for (p, _) in &files {
            shards
                .entry((p.repository_id, p.partition))
                .or_default()
                .push(*p);
        }
        let counted = shards.into_values().max_by_key(Vec::len).unwrap();
        assert!(counted.len() > 3, "{query:?}");
        let units = |after: FilePosition| {
            let mut request = tally_request(&engine, query.clone());
            request.after = Some(after);
            tally(&engine, &request, None).unwrap().execution.work_units
        };
        (
            counted.len() as u64 - 2,
            units(counted[0]) - units(counted[counted.len() - 2]),
        )
    };
    let (files, units) = difference(SearchAst::And(vec![text("needle"), language("rust")]));
    assert_eq!(units, files * TALLY_FILE_UNITS);
    // A phrase's set is not exact: each of its candidates costs a unit and its evaluation more.
    let (files, units) = difference(SearchAst::And(vec![
        literal_query("needle"),
        language("rust"),
    ]));
    assert!(
        units > files * (1 + TALLY_FILE_UNITS),
        "{units} for {files}"
    );
}

#[test]
fn a_cancelled_or_expired_step_returns_no_progress() {
    let engine = corpus();
    let request = tally_request(&engine, literal_query("needle"));
    let workers = pool(4);
    for workers in [None, Some(&workers)] {
        let cancelled = Cancellation::default();
        cancelled.cancel();
        let stopped = [
            (cancelled, Instant::now() + Duration::from_secs(60)),
            // The first unit a step spends reads the clock.
            (Cancellation::default(), Instant::now()),
        ];
        for ((cancellation, deadline), reason) in stopped
            .into_iter()
            .zip([PartialReason::Cancelled, PartialReason::Deadline])
        {
            let step = engine.tally_with_workers(request.clone(), cancellation, deadline, workers);
            let Err(SearchError::NoProgress(stop)) = step else {
                panic!("no progress: {step:?}")
            };
            assert_eq!((stop.reason, stop.shards_pruned), (reason, 0));
        }
    }
}
