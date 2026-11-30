mod common;
use common::*;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
use std::time::{Duration, Instant};
#[test]
fn regex_capture_reserves_source_work_independently_of_membership_verification() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("src/a.rs", &format!("b{}b", "a".repeat(300_000)))],
        )],
        1,
    );
    let mut req = request(
        &engine,
        SearchAst::Regex {
            pattern: "b".into(),
            field: None,
            case_mode: CaseMode::Yes,
        },
    );
    req.options.snippet_bytes = 0;
    req.budget.max_work_units = 700_000;
    // Verification fits the budget and capture does not: capture resumes at the first match, at
    // the file start, and its search for the next match reads the rest of the file. The only
    // file cannot be written, so the scan cannot pass it.
    assert!(matches!(
        engine.search(None, req.clone(), Cancellation::default()),
        Err(SearchError::NoProgress(NoProgress {
            reason: PartialReason::WorkLimit,
            ..
        }))
    ));
    req.options.result_type = ResultType::FileName;
    let page = engine
        .search(None, req.clone(), Cancellation::default())
        .unwrap();
    assert!(page.execution.complete());
    assert_eq!(page.matched(), 1);
    req.options.result_type = ResultType::FileMatch;
    req.budget.max_work_units = 2_000_000;
    let page = engine.search(None, req, Cancellation::default()).unwrap();
    assert!(page.execution.complete());
    assert_eq!(page.matched(), 1);
    assert_eq!(
        files(&page)[0].content_match.as_ref().unwrap().ranges,
        [
            ByteRange::new(0, 1).unwrap(),
            ByteRange::new(300_001, 300_002).unwrap()
        ]
    );
}

#[test]
fn metadata_and_symbols_do_not_charge_entire_source() {
    let e = SearchEngine::new();
    let mut large = file(
        "src/target.rs",
        &"large source content Καλημέρα\n".repeat(10000),
    );
    large.symbols.push(symbol(
        &large,
        "Target",
        corfedo_extract::SymbolType::Function,
        0,
        12,
    ));
    install(&e, &[fixture(identity(1, 1), 0, 1, vec![large])], 1);
    for ast in [
        SearchAst::Filter(FilterAst::PathContains("target".into())),
        SearchAst::Literal {
            text: "Target".into(),
            field: Some(Field::SymbolName),
            case_mode: corfedo_query::CaseMode::Yes,
        },
    ] {
        let symbol = matches!(ast, SearchAst::Literal { .. });
        let mut q = request(&e, ast);
        q.budget.max_work_units = 8000;
        q.options.snippet_bytes = 11;
        let page = e.search(None, q, Cancellation::default()).unwrap();
        assert!(page.execution.complete(), "{:?}", page.execution);
        assert_eq!(page.matched(), 1);
        assert_eq!(files(&page)[0].file.path.as_str(), "src/target.rs");
        // The declaration's stored name range is its first character.
        assert_eq!(
            files(&page)[0]
                .content_match
                .as_ref()
                .map(|c| c.ranges.clone()),
            symbol.then(|| vec![ByteRange::new(0, 1).unwrap()])
        );
    }
}

#[test]
fn metadata_and_content_filter_avoids_irrelevant_source_and_policy_skips() {
    let e = SearchEngine::new();
    let mut inputs = (0..30)
        .map(|i| file(&format!("other/{i}.rs"), &"needle ".repeat(10000)))
        .collect::<Vec<_>>();
    inputs.push(file("src/target.rs", "needle"));
    install(&e, &[fixture(identity(1, 1), 0, 1, inputs)], 1);
    let mut q = request(
        &e,
        SearchAst::And(vec![
            SearchAst::Filter(FilterAst::PathContains("src/".into())),
            literal_query("needle"),
        ]),
    );
    q.budget.max_work_units = 8000;
    q.options.max_file_bytes = 100;
    let page = e.search(None, q, Cancellation::default()).unwrap();
    assert!(page.execution.complete(), "{:?}", page.execution);
    assert_eq!(page.matched(), 1);
    assert_eq!(files(&page)[0].file.path.as_str(), "src/target.rs");
}

#[test]
fn work_limit_is_aggregate_across_shards_and_leaves() {
    let e = SearchEngine::new();
    let fixtures = (1..=30)
        .map(|r| {
            fixture(
                identity(r, r as u128),
                0,
                1,
                (0..5)
                    .map(|i| file(&format!("src/{i}.rs"), &"alpha beta gamma ".repeat(50)))
                    .collect(),
            )
        })
        .collect::<Vec<_>>();
    install(&e, &fixtures, 1);
    let three = || {
        SearchAst::And(vec![
            literal_query("alpha"),
            literal_query("beta"),
            literal_query("gamma"),
        ])
    };
    let request = |query: SearchAst, ids: &[u64]| {
        let mut q = SearchRequest::new(scope(ids), query);
        q.builds = builds(&e)
            .into_iter()
            .filter(|b| ids.contains(&b.repository_id.get()))
            .collect();
        q.options.page_size = MAX_PAGE_SIZE;
        q.options.snippet_bytes = 0;
        q
    };
    let all: Vec<u64> = (1..=30).collect();
    let unbounded = e
        .search(None, request(three(), &all), Cancellation::default())
        .unwrap();
    assert_eq!(unbounded.matched(), 150);
    let units = |q: SearchRequest| {
        let page = e.search(None, q, Cancellation::default()).unwrap();
        assert!(page.execution.complete() && page.next.is_none());
        page.execution.work_units
    };
    let one_leaf = units(request(literal_query("alpha"), &all));
    let one_shard = units(request(three(), &[1]));
    // No shard and no leaf alone reaches the budget; all of them together exceed it.
    let budget = (one_leaf + unbounded.execution.work_units) / 2;
    assert!(one_shard < budget && one_leaf < budget);
    assert!(budget < unbounded.execution.work_units);
    let mut q = request(three(), &all);
    q.budget.max_work_units = budget;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert!(p.execution.work_units <= budget);
    assert!(
        p.execution
            .partial_reasons
            .contains(&PartialReason::WorkLimit)
    );
    // The stop comes after the first selection pass, which covers every shard.
    assert_eq!(p.execution.artifacts_examined, 30, "{:?}", p.execution);
    // The page is a prefix of every result in rank order, and continues at or after its last
    // result.
    let ranks: Vec<RankKey> = files(&p).into_iter().map(rank).collect();
    let every: Vec<RankKey> = files(&unbounded).into_iter().map(rank).collect();
    assert!(!ranks.is_empty() && ranks.len() < every.len());
    assert_eq!(ranks, every[..ranks.len()]);
    let Some(SearchPosition::FileMatch(next)) = p.next else {
        panic!("a stopped page continues")
    };
    assert!(next >= *ranks.last().unwrap());
    assert_eq!(p.execution.retained_results, ranks.len());
}

#[test]
fn cancelled_and_expired_requests_report_distinct_reasons() {
    let e = small();
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(matches!(
        e.search(None, request(&e, SearchAst::MatchAll), cancel),
        Err(SearchError::NoProgress(NoProgress {
            reason: PartialReason::Cancelled,
            ..
        }))
    ));
    assert!(matches!(
        e.search_until(
            None,
            request(&e, SearchAst::MatchAll),
            Cancellation::default(),
            Instant::now() - Duration::from_secs(1),
        ),
        Err(SearchError::NoProgress(NoProgress {
            reason: PartialReason::Deadline,
            ..
        }))
    ));
}

#[test]
fn file_policy_skips_and_unavailable_builds_are_explicit() {
    let e = small();
    let mut q = request(&e, literal_query("alpha"));
    q.options.max_file_bytes = 4;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert!(
        p.execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip)
    );
    let e = SearchEngine::new();
    let f = fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", "alpha")]);
    e.registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            vec![corfedo_search::registry::Placement {
                artifact: f.reference,
                assignment_revision: AssignmentRevision::new(1).unwrap(),
            }],
        )
        .unwrap();
    let mut q = request(&e, literal_query("alpha"));
    q.builds = vec![BuildPin::from(&identity(1, 1))];
    assert!(matches!(
        e.search(None, q, Cancellation::default()),
        Err(SearchError::MissingBuilds)
    ));
}

#[test]
fn selective_byte_presence_skips_large_nonmatching_decoys() {
    let e = SearchEngine::new();
    let mut inputs = (0..50)
        .map(|i| file(&format!("src/{i:03}.rs"), &"x ".repeat(4096)))
        .collect::<Vec<_>>();
    inputs.push(file("src/zzz.rs", "needle"));
    install(&e, &[fixture(identity(1, 1), 0, 1, inputs)], 1);
    let mut q = request(
        &e,
        SearchAst::Literal {
            text: "needle".into(),
            field: None,
            case_mode: CaseMode::Yes,
        },
    );
    q.budget.max_work_units = 8000;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert_eq!(p.matched(), 1);
    assert_eq!(files(&p)[0].file.path.as_str(), "src/zzz.rs");
}

#[test]
fn a_full_response_stops_after_the_last_written_hit_and_continues_there() {
    let e = SearchEngine::new();
    let inputs = (0..200)
        .map(|i| file(&format!("src/{i:03}.rs"), &"alpha ".repeat(3000)))
        .collect();
    install(&e, &[fixture(identity(1, 1), 0, 1, inputs)], 1);
    let mut q = request(&e, literal_query("alpha"));
    q.options.page_size = 200;
    q.options.snippet_bytes = 16 * 1024;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let p = e.search(None, q.clone(), Cancellation::default()).unwrap();
        pages += 1;
        assert!(
            files(&p)
                .iter()
                .map(|h| h.content_match.as_ref().map_or(0, |c| c
                    .chunks
                    .iter()
                    .map(|ch| ch.content.len())
                    .sum::<usize>())
                    + h.file.path.as_str().len())
                .sum::<usize>()
                <= MAX_RESPONSE_BYTES
        );
        let truncated = p
            .execution
            .partial_reasons
            .contains(&PartialReason::OutputTruncated);
        if truncated {
            // Every candidate is a hit: the page continues after the last hit it wrote.
            assert!(files(&p).len() < 200);
            assert_eq!(
                p.next,
                Some(SearchPosition::FileMatch(rank(files(&p).last().unwrap())))
            );
        } else {
            assert!(p.execution.complete());
        }
        seen.extend(files(&p).into_iter().map(rank));
        q.after = p.next;
        if q.after.is_none() {
            break;
        }
    }
    assert!(pages > 1);
    assert_eq!(seen.len(), 200);
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn rare_byte_candidates_complete_without_visiting_every_file() {
    let e = SearchEngine::new();
    let mut inputs = (0..10000)
        .map(|i| file(&format!("src/{i:05}.rs"), "unrelated"))
        .collect::<Vec<_>>();
    inputs.push(file("src/target.rs", "needle"));
    install(&e, &[fixture(identity(1, 1), 0, 1, inputs)], 1);
    let ast = SearchAst::Literal {
        text: "needle".into(),
        field: None,
        case_mode: CaseMode::Yes,
    };
    let mut q = request(&e, ast.clone());
    q.budget.max_work_units = 8000;
    let page = e.search(None, q, Cancellation::default()).unwrap();
    assert!(page.execution.complete(), "{:?}", page.execution);
    assert_eq!(page.matched(), 1);
    assert_eq!(files(&page)[0].file.path.as_str(), "src/target.rs");
    // Exhaustion during candidate allocation cannot produce a complete empty page.
    let mut q = request(&e, ast);
    q.budget.max_work_units = 100;
    assert!(matches!(
        e.search(None, q, Cancellation::default()),
        Err(SearchError::NoProgress(NoProgress {
            reason: PartialReason::WorkLimit,
            ..
        }))
    ));
}

#[test]
fn rare_symbol_candidates_map_across_empty_files_without_scanning_all_files() {
    let e = SearchEngine::new();
    let mut inputs = (0..4000)
        .map(|i| {
            let mut f = file(&format!("src/{i:05}.rs"), "declaration");
            if i % 3 == 1 {
                f.symbols.push(symbol(
                    &f,
                    "Common",
                    corfedo_extract::SymbolType::Function,
                    0,
                    11,
                ));
            }
            f
        })
        .collect::<Vec<_>>();
    let last = inputs.last_mut().unwrap();
    last.symbols.push(symbol(
        last,
        "RareName",
        corfedo_extract::SymbolType::Function,
        0,
        11,
    ));
    let fixture = fixture(identity(1, 1), 0, 1, inputs);
    let reader = fixture.reader.clone();
    let mut global = 0;
    for ordinal in 0..reader.file_count() {
        for _ in reader.file(ordinal).symbols() {
            assert_eq!(reader.symbol(global).file(), ordinal);
            global += 1;
        }
    }
    assert_eq!(global, reader.symbol_count());
    install(&e, &[fixture], 1);
    let mut q = request(
        &e,
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Equals {
            text: "RareName".into(),
            case_mode: corfedo_query::CaseMode::Yes,
        })),
    );
    // Verifying every file would cost far more than this budget, which leaves out the excerpt.
    q.budget.max_work_units = 3500;
    q.options.snippet_bytes = 0;
    let page = e.search(None, q, Cancellation::default()).unwrap();
    assert!(page.execution.complete(), "{:?}", page.execution);
    assert_eq!(page.matched(), 1);
    assert_eq!(files(&page)[0].file.path.as_str(), "src/03999.rs");
}

#[test]
fn literals_narrow_files_without_unicode_or_punctuation_normalization() {
    let e = SearchEngine::new();
    let mut inputs = (0..10000)
        .map(|i| file(&format!("src/{i:05}.rs"), "unrelated"))
        .collect::<Vec<_>>();
    inputs.push(file("src/target.rs", "café HTTPClient"));
    install(&e, &[fixture(identity(1, 1), 0, 1, inputs)], 1);
    for ast in [
        literal_query("café"),
        SearchAst::And(vec![literal_query("café"), literal_query("HTTPClient")]),
        SearchAst::Or(vec![literal_query("café"), literal_query("notpresent")]),
        SearchAst::Literal {
            text: "httpclient".into(),
            field: Some(Field::Content),
            case_mode: corfedo_query::CaseMode::No,
        },
        SearchAst::Literal {
            text: "café httpclient".into(),
            field: None,
            case_mode: CaseMode::No,
        },
    ] {
        let mut q = request(&e, ast);
        // Below one unit per file of the scope: the literals narrow the files through postings.
        // The budget includes the statistics and evidence of a ranking term such as
        // `HTTPClient`.
        q.budget.max_work_units = 9000;
        let page = e.search(None, q, Cancellation::default()).unwrap();
        assert!(page.execution.complete(), "{:?}", page.execution);
        assert_eq!(page.matched(), 1);
        assert_eq!(files(&page)[0].file.path.as_str(), "src/target.rs");
    }
}

#[test]
fn work_limit_during_superindex_evaluation_stops_before_any_shard() {
    let e = SearchEngine::new();
    let fixtures = (1..=8)
        .map(|r| {
            fixture(
                identity(r, r as u128),
                0,
                1,
                vec![file("src/a.rs", "alpha beta gamma delta\n")],
            )
        })
        .collect::<Vec<_>>();
    install(&e, &fixtures, 1);
    let query = SearchAst::And(vec![literal_query("alpha"), literal_query("gamma")]);
    let preparation = corfedo_search::plan::QueryPlan::new(query.clone())
        .unwrap()
        .preparation_units();
    let mut q = SearchRequest::new(scope(&(1..=8).collect::<Vec<_>>()), query);
    q.builds = builds(&e);
    // Preparation and shard selection fit; the superindex expression does not.
    q.budget.max_work_units = preparation + 8 * 64 + 1;
    let Err(SearchError::NoProgress(stop)) = e.search(None, q, Cancellation::default()) else {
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

#[test]
fn a_page_of_file_name_matches_skips_capture_in_files_whose_name_cannot_match() {
    let e = SearchEngine::new();
    // Files named after the literal fill the page and the hit after it; every other file ranks
    // after them, so the large files are not read.
    let mut files: Vec<_> = (0..21)
        .map(|i| file(&format!("m{i:02}/parser.rs"), "fn parser() {}\n"))
        .collect();
    let body = format!("parser\n{}", "let x = parser(y);\n".repeat(20_000));
    files.extend((0..10).map(|i| file(&format!("src/use{i}.rs"), &body)));
    install(&e, &[fixture(identity(1, 1), 0, 1, files)], 1);
    let mut q = SearchRequest::new(scope(&[1]), literal_query("parser"));
    q.builds = builds(&e);
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert!(p.execution.complete());
    assert_eq!(p.results.len(), 20);
    assert!(paths(&p).iter().all(|path| path.ends_with("/parser.rs")));
    assert_eq!(p.next, Some(p.results[19].position(ResultType::FileMatch)));
    assert!(
        p.execution.work_units < 2 * body.len() as u64,
        "{}",
        p.execution.work_units
    );
}

#[test]
fn a_capture_stopped_by_the_work_limit_stays_within_the_budget_and_continues() {
    use corfedo_shard::grams::{UNIT_BYTES as U, UNIT_OVERLAP};
    let e = SearchEngine::new();
    let large = format!("{}{}", "alpha beta\n".repeat(100), "x".repeat(100_000));
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("src/a.rs", "alpha beta\n"), file("src/b.rs", &large)],
        )],
        1,
    );
    // Literals that are not identifiers give no ranking terms, so the hits rank by position and
    // capture is a hit's last reading of its content.
    let query = SearchAst::And(vec![literal_query("alpha "), literal_query(" beta")]);
    let mut q = request(&e, query);
    q.options.snippet_bytes = 0;
    let all = e.search(None, q.clone(), Cancellation::default()).unwrap();
    assert!(all.execution.complete() && all.next.is_none());
    assert_eq!(all.matched(), 2);
    let full = all.execution.work_units;
    // Each first-match check in `src/b.rs` reserves the window of the leaf's first candidate
    // unit and settles it before the next check; capture holds both leaves' windows until it
    // settles them to the bytes read, which are the whole windows: capture reads every
    // occurrence. So the complete search's work includes both windows, and a budget below it by
    // less than one window, which leaves room for one window but not two, stops in that capture.
    let window = (U + UNIT_OVERLAP) as u64;
    assert!(full > 2 * window);
    q.budget.max_work_units = full;
    let complete = e.search(None, q.clone(), Cancellation::default()).unwrap();
    assert!(complete.execution.complete());
    assert_eq!(complete.execution.work_units, full);
    q.budget.max_work_units = full - window + window / 4;
    let stopped = e.search(None, q.clone(), Cancellation::default()).unwrap();
    assert!(stopped.execution.work_units <= q.budget.max_work_units);
    assert_eq!(
        stopped.execution.partial_reasons,
        [PartialReason::WorkLimit]
    );
    assert_eq!(files(&stopped).len(), 1);
    assert_eq!(files(&stopped)[0].file.path.as_str(), "src/a.rs");
    assert_eq!(
        stopped.next,
        Some(stopped.results[0].position(ResultType::FileMatch))
    );
    q.after = stopped.next;
    q.budget = ExecutionBudget::default();
    let rest = e.search(None, q, Cancellation::default()).unwrap();
    assert!(rest.execution.complete() && rest.next.is_none());
    assert_eq!(files(&rest).len(), 1);
    assert_eq!(files(&rest)[0].content_match, files(&all)[1].content_match);
}

#[test]
fn a_capture_stopped_early_completes_within_the_budget_of_the_complete_capture() {
    // The regex's last match before the stop lies on the file's only line, which runs to the
    // file end: the stopped capture is settled to at most what the complete one is charged.
    let e = SearchEngine::new();
    let text = format!("alpha alpha {}", "x".repeat(20_000));
    install(
        &e,
        &[fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", &text)])],
        1,
    );
    let mut q = request(
        &e,
        SearchAst::Regex {
            pattern: r"alpha(?:.*gamma)?".into(),
            field: None,
            case_mode: CaseMode::Yes,
        },
    );
    q.options.snippet_bytes = 0;
    let complete = e.search(None, q.clone(), Cancellation::default()).unwrap();
    assert!(complete.execution.complete());
    let ranges = |page: &SearchPage| files(page)[0].content_match.clone().unwrap();
    assert_eq!(ranges(&complete).ranges.len(), 2);
    q.options.max_ranges_per_hit = 1;
    q.budget.max_work_units = complete.execution.work_units;
    let stopped = e.search(None, q, Cancellation::default()).unwrap();
    assert!(stopped.execution.complete(), "{:?}", stopped.execution);
    assert!(stopped.execution.work_units <= complete.execution.work_units);
    assert!(ranges(&stopped).ranges_truncated);
    assert_eq!(ranges(&stopped).ranges, ranges(&complete).ranges[..1]);
}
