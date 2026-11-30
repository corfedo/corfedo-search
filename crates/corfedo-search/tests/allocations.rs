//! Candidate files that pass the index filter but do not match allocate nothing: a
//! query over a shard with many such files allocates exactly as often as over a shard
//! with few. The test binary owns the global allocator, so it holds a single test.
mod common;
use common::*;
use corfedo_query::{CaseMode, FilterAst, SearchAst};
use corfedo_search::*;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Shard with `misses` files holding every quadgram of the queried literals without the
/// literals, and one matching file.
fn engine(misses: usize) -> SearchEngine {
    let engine = SearchEngine::new();
    let mut files: Vec<_> = (0..misses)
        .map(|i| {
            file(
                &format!("src/miss{i:03}.rs"),
                "abcd ABCD cdef CDEF abcdeX def7 defg\n",
            )
        })
        .collect();
    files.push(file("src/zz_hit.rs", "fn abcdef7() {}\n"));
    install(&engine, &[fixture(identity(1, 1), 0, 1, files)], 1);
    engine
}

/// Allocation count (allocations and reallocations) and work units of one search.
fn measure(engine: &SearchEngine, query: &SearchAst, result_type: ResultType) -> (usize, u64) {
    let search = || {
        let mut request = request(engine, query.clone());
        request.options.result_type = result_type;
        engine
            .search(None, request, Cancellation::default())
            .unwrap()
    };
    // Warm lazily initialized state (regex caches, thread locals).
    let expected = search();
    let region = Region::new(GLOBAL);
    let page = search();
    let stats = region.change();
    assert_eq!(page.results, expected.results);
    assert_eq!(matched(&page), 1, "{query:?}");
    assert!(page.execution.complete());
    (
        stats.allocations + stats.reallocations,
        page.execution.work_units,
    )
}

#[test]
fn non_matching_candidate_files_allocate_nothing() {
    let (few, many) = (engine(8), engine(64));
    let literal = |text: &str, case_mode| SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode,
    };
    let regex = |pattern: &str| SearchAst::Regex {
        pattern: pattern.into(),
        field: None,
        case_mode: CaseMode::Yes,
    };
    let queries = [
        literal("abcdef", CaseMode::No),
        literal("abcdef", CaseMode::Yes),
        regex("abcdef[0-9]"),
        SearchAst::And(vec![
            literal("abcdef", CaseMode::No),
            SearchAst::Filter(FilterAst::PathContains("src/".into())),
        ]),
        SearchAst::Or(vec![
            literal("abcdef7", CaseMode::Yes),
            literal("bcdefg", CaseMode::Yes),
        ]),
        SearchAst::And(vec![
            literal("abcdef", CaseMode::No),
            SearchAst::Not(Box::new(literal("abcdeX", CaseMode::Yes))),
        ]),
    ];
    for query in &queries {
        for result_type in [
            ResultType::FileMatch,
            ResultType::FileName,
            ResultType::Repository,
        ] {
            let (few_allocations, few_work) = measure(&few, query, result_type);
            let (many_allocations, many_work) = measure(&many, query, result_type);
            assert!(
                many_work > few_work + 56 * 20,
                "{query:?} {result_type:?}: extra files were not verified"
            );
            assert_eq!(
                many_allocations, few_allocations,
                "{query:?} {result_type:?}: allocations grow with non-matching candidates"
            );
        }
    }
}
