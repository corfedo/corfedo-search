//! Repository results of the search against the reference: one result per repository with
//! a hit, in repository order, on the hand-built fixtures and on seeded random corpora and trees,
//! with page sizes 1 and 2, unbounded and under small work budgets. Each page is the reference
//! order's slice after the request's position, `next` lies at or after its last result and before
//! the next result of the order, and the pages of the searches that make progress join to the order.
//! Deterministic cases pin `next` at a repository without a hit that a full page's lookahead
//! committed, and no progress only before the first repository is committed.
use crate::common::Seed;
use crate::engine::random_corpus;
use crate::files::{Corpus, UNBOUNDED, options, stopped};
use crate::planner::random_tree;
use crate::support::*;
use corfedo_model::{PartialReason, RepositoryId};
use corfedo_search::{RepositoryRank, SearchError, SearchPage, SearchPosition, SearchResult};

/// The repositories of `page`'s results.
fn results(page: &SearchPage) -> Vec<RepositoryId> {
    page.results
        .iter()
        .map(|r| match r {
            SearchResult::Repository(rank) => {
                assert_eq!(rank.relevance, 0);
                rank.identity
            }
            SearchResult::File(_) => panic!("a repository result"),
        })
        .collect()
}

/// The repository of a repository search's `next`.
fn next(page: &SearchPage) -> Option<RepositoryId> {
    page.next.as_ref().map(|n| match n {
        SearchPosition::Repository(rank) => rank.identity,
        SearchPosition::FileMatch(_) | SearchPosition::FileName(_) => {
            panic!("a repository position")
        }
    })
}

fn position(repository: RepositoryId) -> SearchPosition {
    SearchPosition::Repository(RepositoryRank {
        relevance: 0,
        identity: repository,
    })
}

/// What the comparisons covered.
#[derive(Default, Debug)]
struct Coverage {
    results: usize,
    stopped: usize,
    no_progress: usize,
}

/// Follows `next` from the start for `query` over `corpus` with `options` and compares every page
/// and the joined pages with the reference. With `seed`, each search runs within a random part of
/// the work the unbounded search at its position spends, the budget doubling after a search without
/// progress until one makes progress.
fn follow(
    corpus: &Corpus,
    query: &PreparedQuery,
    options: SearchOptions,
    mut seed: Option<&mut Seed>,
    case: &str,
    coverage: &mut Coverage,
) {
    let expected: Vec<RepositoryId> = search(&corpus.request(query, options))
        .repositories()
        .iter()
        .map(|r| r.repository)
        .collect();
    let mut after: Option<RepositoryId> = None;
    let mut joined = vec![];
    for searches in 0.. {
        assert!(
            searches <= corpus.scope.len(),
            "{case}: searches without an end"
        );
        let at = after.map(position);
        let page = match seed.as_deref_mut() {
            None => corpus.search(query, options, UNBOUNDED, at).unwrap(),
            Some(seed) => {
                let full = corpus
                    .search(query, options, UNBOUNDED, at.clone())
                    .unwrap()
                    .execution
                    .work_units;
                let mut units = 1 + seed.next(full as usize) as u64;
                loop {
                    match corpus.search(query, options, units, at.clone()) {
                        Ok(page) => break page,
                        Err(SearchError::NoProgress(stop)) => {
                            assert_eq!(stop.reason, PartialReason::WorkLimit, "{case}");
                            coverage.no_progress += 1;
                            units *= 2;
                        }
                        Err(e) => panic!("{case}: {e}"),
                    }
                }
            }
        };
        let stop = stopped(&page);
        coverage.stopped += usize::from(stop);
        let start = expected.partition_point(|r| after.is_some_and(|a| *r <= a));
        let got = results(&page);
        let end = start + got.len();
        assert!(end <= expected.len(), "{case}: more results than the order");
        assert_eq!(
            got,
            expected[start..end],
            "{case}: the page after {after:?}"
        );
        if !stop {
            assert_eq!(
                got.len(),
                options.page_size.min(expected.len() - start),
                "{case}: a page without a stop is full unless the order ends"
            );
        }
        coverage.results += got.len();
        joined.extend(got.iter().copied());
        let Some(next) = next(&page) else {
            assert_eq!(
                end,
                expected.len(),
                "{case}: a result follows a page without next"
            );
            break;
        };
        match (got.last(), after) {
            (Some(last), _) => assert!(next >= *last, "{case}: next before the last result"),
            (None, Some(after)) => assert!(next > after, "{case}: next without progress"),
            (None, None) => {}
        }
        if let Some(r) = expected.get(end) {
            assert!(next < *r, "{case}: next at or after the next result");
        }
        after = Some(next);
    }
    assert_eq!(joined, expected, "{case}: the joined pages");
}

/// Follows page sizes 1 and 2 for `query`, unbounded and under budgets.
fn compare(
    corpus: &Corpus,
    query: &PreparedQuery,
    max_file_bytes: usize,
    seed: &mut Seed,
    case: &str,
    coverage: &mut Coverage,
) {
    for page_size in [1, 2] {
        let options = options(ResultType::Repository, page_size, max_file_bytes);
        follow(
            corpus,
            query,
            options,
            None,
            &format!("{case} page {page_size}"),
            coverage,
        );
        let case = format!("{case} page {page_size} under budgets");
        follow(corpus, query, options, Some(seed), &case, coverage);
    }
}

/// Repositories 1 to `n`, each of `partitions` shards with the files `files` gives a repository
/// and a partition.
fn repositories(
    n: u64,
    partitions: usize,
    files: impl Fn(u64, usize) -> Vec<FileInput>,
) -> Vec<Fixture> {
    (1..=n)
        .flat_map(|id| repository(id, (0..partitions).map(|p| files(id, p)).collect()))
        .collect()
}

#[test]
fn repository_results_equal_the_reference_on_the_hand_built_fixtures() {
    use crate::evaluator::{caches, handlers, parsers, retries};
    let mut seed = Seed(0x9e90);
    let corpora: Vec<Vec<Fixture>> = vec![
        [retries(), handlers(), parsers(), caches()]
            .into_iter()
            .flatten()
            .collect(),
        // Repository 3 has no hit, 2 and 5 hit in their last shard only.
        repositories(6, 2, |id, p| match (id, p) {
            (3, _) => vec![file(&format!("a{p}.rs"), "nothing\n")],
            (2 | 5, 1) => vec![file("b.rs", "retry budget\n")],
            (2 | 5, _) => vec![file("a.rs", "retry\n")],
            _ => vec![
                file(&format!("a{p}.rs"), "budget\n"),
                file(&format!("b{p}.rs"), "retry\n"),
            ],
        }),
    ];
    let queries = [
        text("retry budget"),
        literal_query("retry budget"),
        and(vec![text("retry"), not(text("budget"))]),
        or(vec![text("handler"), regex("^empty")]),
        and(vec![text("token"), not(language("go"))]),
        language("go"),
        SearchAst::MatchAll,
    ];
    let mut coverage = Coverage::default();
    for (i, fixtures) in corpora.into_iter().enumerate() {
        let corpus = Corpus::served(fixtures);
        for (j, ast) in queries.iter().enumerate() {
            for limit in [8, SearchOptions::default().max_file_bytes] {
                let case = format!("corpus {i} query {j} limit {limit}");
                compare(
                    &corpus,
                    &prepare(ast.clone()),
                    limit,
                    &mut seed,
                    &case,
                    &mut coverage,
                );
            }
        }
    }
    assert!(
        coverage.results > 100 && coverage.stopped > 10 && coverage.no_progress > 10,
        "{coverage:?}"
    );
}

#[test]
fn repository_results_equal_the_reference_on_random_corpora_and_trees() {
    let mut seed = Seed(0x2e905);
    let mut coverage = Coverage::default();
    let mut trees = 0;
    for corpus in 0..16 {
        let served = Corpus::new(random_corpus(&mut seed), &mut seed, false);
        let limit = [24, SearchOptions::default().max_file_bytes][corpus % 2];
        for q in 0..12 {
            let ast = random_tree(&mut seed, 3);
            let Ok(query) = PreparedQuery::new(ast.clone()) else {
                continue;
            };
            let case = format!("corpus {corpus} query {q} limit {limit} {ast:?}");
            compare(&served, &query, limit, &mut seed, &case, &mut coverage);
            trees += 1;
        }
    }
    assert!(
        trees > 150 && coverage.results > 200 && coverage.stopped > 50 && coverage.no_progress > 50,
        "{trees} trees, {coverage:?}"
    );
}

#[test]
fn a_full_page_commits_the_repositories_without_a_hit_its_lookahead_passes() {
    // Repositories 1 and 3 hit; 2 has no hit.
    let corpus = Corpus::served(repositories(3, 1, |id, _| {
        vec![file("a.rs", if id == 2 { "nothing\n" } else { "retry\n" })]
    }));
    let query = prepare(text("retry"));
    let options = options(
        ResultType::Repository,
        1,
        SearchOptions::default().max_file_bytes,
    );
    let page = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    assert_eq!(results(&page), [repo(1)]);
    assert_eq!(next(&page), Some(repo(2)));
    let page = corpus
        .search(&query, options, UNBOUNDED, Some(position(repo(2))))
        .unwrap();
    assert_eq!(results(&page), [repo(3)]);
    assert_eq!(next(&page), None);
}

#[test]
fn a_repository_search_makes_progress_once_it_commits_a_repository() {
    // The superindex admits both shards of repository 1, which hold both phrases, but no file
    // of it holds both; repository 2 hits.
    let corpus = Corpus::served(repositories(2, 2, |id, p| match id {
        1 => vec![
            file(&format!("a{p}.rs"), "retry\n"),
            file(&format!("b{p}.rs"), "budget\n"),
        ],
        _ => vec![file(&format!("f{p}.rs"), "retry budget\n")],
    }));
    let query = prepare(and(vec![literal_query("retry"), literal_query("budget")]));
    let options = options(
        ResultType::Repository,
        1,
        SearchOptions::default().max_file_bytes,
    );
    let full = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    assert_eq!(results(&full), [repo(2)]);
    let outcomes: Vec<Option<SearchPage>> = (1..=full.execution.work_units)
        .map(|units| match corpus.search(&query, options, units, None) {
            Ok(page) => Some(page),
            Err(SearchError::NoProgress(stop)) => {
                assert_eq!(stop.reason, PartialReason::WorkLimit);
                None
            }
            Err(e) => panic!("{e}"),
        })
        .collect();
    // No progress until repository 1 is committed, then pages that end there or hold
    // repository 2.
    let first = outcomes.iter().position(Option::is_some).unwrap();
    assert!(first > 0);
    assert!(outcomes[first..].iter().all(Option::is_some));
    let page = outcomes[first].as_ref().unwrap();
    assert!(results(page).is_empty() && next(page) == Some(repo(1)));
    for page in outcomes[first..].iter().flatten() {
        match results(page).as_slice() {
            [] => assert_eq!(next(page), Some(repo(1))),
            [r] => assert_eq!(*r, repo(2)),
            other => panic!("{other:?}"),
        }
    }
}
