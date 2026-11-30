//! Tally against the reference, on the hand-built fixtures and on seeded random corpora with
//! random trees of text, phrase, regex and filter leaves, under a file policy that most random
//! files exceed and under the default one. An unbounded step's total, per-repository and
//! per-language counts equal the reference tally. Under random parts of the work an unbounded step
//! from each position spends, the budget doubling after a step without progress, each step counts exactly the reference's files after its position
//! up to and including its `next`, stays within its budget and names its stop when it has a
//! `next`, and the steps followed through `next` add up to the reference tally. Both hold with and
//! without workers. Hand-built cases pin that an exact text tally counts files over the size limit
//! without a file-policy skip, and that a counted file of an exact set costs one unit for a
//! negation, a union and match-all.
use crate::common::{Seed, budget, fan_out_pool, scope};
use crate::engine::random_corpus;
use crate::files::{Corpus, UNBOUNDED};
use crate::plan::QueryPlan;
use crate::planner::random_tree;
use crate::support::*;
use corfedo_model::PartialReason;
use corfedo_search::{Cancellation, SearchError, TallyRequest, TallyStep, WorkerPool};
use std::time::{Duration, Instant};

/// A pool on which every walk with more than one shard fans out.
fn pool() -> WorkerPool {
    fan_out_pool(4, Box::new(|| Some(Box::new(()) as Box<dyn Send>)))
}

/// A tally step of `query` over `corpus` after `after` within `units`.
fn step(
    corpus: &Corpus,
    query: &PreparedQuery,
    max_file_bytes: usize,
    units: u64,
    after: Option<FilePosition>,
    workers: Option<&WorkerPool>,
) -> Result<TallyStep, SearchError> {
    let ids: Vec<u64> = corpus.scope.iter().map(|r| r.get()).collect();
    let mut request = TallyRequest::new(scope(&ids), query.clone());
    request.builds = corpus.pins.clone();
    request.max_file_bytes = max_file_bytes;
    request.budget = budget(units);
    request.after = after;
    corpus.engine.tally_with_workers(
        request,
        Cancellation::default(),
        Instant::now() + Duration::from_secs(60),
        workers,
    )
}

fn counts(step: &TallyStep) -> Tally {
    Tally {
        files: step.files,
        repositories: step.repositories.clone(),
        languages: step.languages.clone(),
    }
}

fn add(total: &mut Tally, step: &TallyStep) {
    total.files += step.files;
    for (repository, n) in &step.repositories {
        *total.repositories.entry(*repository).or_default() += n;
    }
    for (label, n) in &step.languages {
        *total.languages.entry(label.clone()).or_default() += n;
    }
}

/// The reference's counts of the pinned files of `corpus` for which `query` is true after `after`
/// up to and including `next`.
fn window(
    corpus: &Corpus,
    query: &PreparedQuery,
    max_file_bytes: usize,
    after: Option<FilePosition>,
    next: Option<FilePosition>,
) -> Tally {
    let mut out = Tally::default();
    for fixture in corpus.pinned() {
        for file in files(&fixture.reader) {
            let p = file.position;
            if after.is_some_and(|a| p <= a)
                || next.is_some_and(|n| p > n)
                || truth(query, &file, max_file_bytes) != Truth::True
            {
                continue;
            }
            out.files += 1;
            *out.repositories.entry(p.repository_id).or_default() += 1;
            *out.languages.entry(file.language.to_owned()).or_default() += 1;
        }
    }
    out
}

/// What the comparisons covered.
#[derive(Default, Debug)]
struct Coverage {
    /// Queries with counted files whose candidate sets are exact, and not exact.
    exact: usize,
    inexact: usize,
    /// Queries with a text node and counted files.
    text: usize,
    /// Steps a stop ended, those whose `next` lies inside a shard, and budgets without progress.
    stopped: usize,
    inside: usize,
    no_progress: usize,
}

/// Compares the tally of `query` over `corpus` under `max_file_bytes` with the reference,
/// unbounded and under random budgets, with and without `pool`.
fn compare(
    corpus: &Corpus,
    query: &PreparedQuery,
    max_file_bytes: usize,
    seed: &mut Seed,
    pool: &WorkerPool,
    case: &str,
    coverage: &mut Coverage,
) {
    // The budgets draw from their own seed: the units of a step with workers vary between runs,
    // and the draws they bound must not move the corpora and trees that follow.
    let mut budgets = Seed(seed.next(1 << 31) as u64);
    let pinned = corpus.pinned();
    let shards: Vec<_> = pinned.iter().map(|f| &*f.reader).collect();
    let expected = tally(query, &shards, max_file_bytes);
    assert_eq!(
        expected,
        window(corpus, query, max_file_bytes, None, None),
        "{case}"
    );
    let candidates: u64 = shards.iter().map(|r| u64::from(r.file_count())).sum();
    for workers in [None, Some(pool)] {
        let case = format!("{case} workers {}", workers.is_some());
        let whole = step(corpus, query, max_file_bytes, UNBOUNDED, None, workers).unwrap();
        assert_eq!(whole.next, None, "{case}");
        assert_eq!(counts(&whole), expected, "{case}");
        let mut after = None;
        let mut sum = Tally::default();
        for steps in 0.. {
            // Each step deals with a candidate, and the corpus has fewer than that many files.
            assert!(steps <= candidates, "{case}: steps without an end");
            let full = step(corpus, query, max_file_bytes, UNBOUNDED, after, workers)
                .unwrap()
                .execution
                .work_units;
            // A third of the steps run within any part of that work, a third within its second
            // half and a third within its last 100 units, where the candidates are counted.
            let least = match budgets.next(3) {
                0 => 0,
                1 => full / 2,
                _ => full.saturating_sub(100),
            };
            let mut units = least + 1 + budgets.next((full - least) as usize) as u64;
            let taken = loop {
                match step(corpus, query, max_file_bytes, units, after, workers) {
                    Ok(taken) => break taken,
                    Err(SearchError::NoProgress(stop)) => {
                        assert_eq!(stop.reason, PartialReason::WorkLimit, "{case}");
                        assert!(stop.execution.work_units <= units, "{case}");
                        coverage.no_progress += 1;
                        units *= 2;
                    }
                    Err(e) => panic!("{case}: {e}"),
                }
            };
            assert!(taken.execution.work_units <= units, "{case}");
            assert_eq!(
                counts(&taken),
                window(corpus, query, max_file_bytes, after, taken.next),
                "{case}: the step after {after:?} to {:?}",
                taken.next
            );
            add(&mut sum, &taken);
            let Some(next) = taken.next else {
                break;
            };
            assert!(
                after.is_none_or(|a| next > a),
                "{case}: next without progress"
            );
            assert!(
                taken
                    .execution
                    .partial_reasons
                    .contains(&PartialReason::WorkLimit),
                "{case}: a step with next names its stop"
            );
            coverage.stopped += 1;
            coverage.inside += usize::from(next.file_ordinal != u32::MAX);
            after = Some(next);
        }
        assert_eq!(sum, expected, "{case}: the steps");
    }
    if expected.files > 0 {
        let plan = QueryPlan::from_prepared(query.clone()).unwrap();
        coverage.exact += usize::from(plan.exact_sets());
        coverage.inexact += usize::from(!plan.exact_sets());
        coverage.text += usize::from(plan.has_text());
    }
}

#[test]
fn tallies_equal_the_reference_on_the_hand_built_fixtures() {
    use crate::evaluator::{caches, handlers, parsers, retries};
    let mut seed = Seed(0x7a11);
    let pool = pool();
    let cases: Vec<(Vec<Fixture>, Vec<SearchAst>)> = vec![
        (
            retries(),
            vec![
                text("retry budget"),
                or(vec![text("budget"), literal_query("is fine")]),
                and(vec![text("retry"), not(text("budget"))]),
                and(vec![text("budget"), literal_query("retry budget")]),
                regex("retr(y|ies)"),
                SearchAst::MatchAll,
            ],
        ),
        (
            handlers(),
            vec![
                and(vec![text("handler"), language("go")]),
                and(vec![text("handler"), not(language("go"))]),
                language("go"),
            ],
        ),
        (
            parsers(),
            vec![or(vec![text("parser config"), regex("^empty")])],
        ),
        (
            caches(),
            vec![
                text("token cache"),
                and(vec![text("cache"), not(text("token"))]),
            ],
        ),
    ];
    let mut coverage = Coverage::default();
    for (i, (fixtures, queries)) in cases.into_iter().enumerate() {
        let corpus = Corpus::served(fixtures);
        for (j, ast) in queries.iter().enumerate() {
            for limit in [16, SearchOptions::default().max_file_bytes] {
                compare(
                    &corpus,
                    &prepare(ast.clone()),
                    limit,
                    &mut seed,
                    &pool,
                    &format!("fixture {i} query {j} limit {limit}"),
                    &mut coverage,
                );
            }
        }
    }
    assert!(
        coverage.exact > 0 && coverage.inexact > 0 && coverage.text > 0 && coverage.stopped > 0,
        "{coverage:?}"
    );
}

/// Repository 70: one shard of Rust files with `retry`, `budget`, both or neither, every third
/// one longer than 16 bytes.
fn counted() -> Vec<Fixture> {
    let words = ["retry", "budget", "retry budget", "nothing"];
    let files = (0..24)
        .map(|i| {
            let tail = if i % 3 == 0 { " and a longer tail" } else { "" };
            file(
                &format!("src/f{i:02}.rs"),
                &format!("{}{tail}\n", words[i % 4]),
            )
        })
        .collect();
    repository(70, vec![files])
}

#[test]
fn an_exact_text_tally_counts_files_over_the_size_limit_without_a_skip() {
    let corpus = Corpus::served(counted());
    let pinned = corpus.pinned();
    let shards: Vec<_> = pinned.iter().map(|f| &*f.reader).collect();
    let over = |query: &PreparedQuery| {
        files(shards[0])
            .iter()
            .filter(|f| f.content_len > 16 && truth(query, f, 16) == Truth::True)
            .count()
    };
    // A text node's truth does not read the content: the files over the limit count, and the
    // step evaluates no content leaf, so it marks no file-policy skip.
    let query = prepare(text("retry"));
    let taken = step(&corpus, &query, 16, UNBOUNDED, None, None).unwrap();
    assert_eq!(taken.next, None);
    assert_eq!(taken.execution.partial_reasons, []);
    assert_eq!(counts(&taken), tally(&query, &shards, 16));
    assert_eq!(taken.files, 12);
    assert_eq!(over(&query), 4);
    // The phrase is unknown in the files over the limit: they do not count and the step marks
    // the skip.
    let phrase = prepare(literal_query("retry"));
    let taken = step(&corpus, &phrase, 16, UNBOUNDED, None, None).unwrap();
    assert_eq!(taken.files, 8);
    assert_eq!(counts(&taken), tally(&phrase, &shards, 16));
    assert!(
        taken
            .execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip)
    );
}

#[test]
fn a_counted_file_of_a_negated_united_or_match_all_set_costs_one_unit() {
    use corfedo_search::TALLY_FILE_UNITS;
    let corpus = Corpus::served(counted());
    let pinned = corpus.pinned();
    let reader = &*pinned[0].reader;
    for ast in [
        and(vec![text("retry"), not(text("budget"))]),
        or(vec![text("retry"), text("budget")]),
        SearchAst::MatchAll,
    ] {
        let query = prepare(ast.clone());
        assert!(
            QueryPlan::from_prepared(query.clone())
                .unwrap()
                .exact_sets(),
            "{ast:?}"
        );
        let counted: Vec<FilePosition> = files(reader)
            .iter()
            .filter(|f| truth(&query, f, 16) == Truth::True)
            .map(|f| f.position)
            .collect();
        assert!(counted.len() > 3, "{ast:?}");
        // Two steps from positions in the one shard prepare it alike and create the same
        // repository and language entries: their work differs by the files counted between the
        // positions alone, also those over the size limit.
        let units = |after: FilePosition| {
            let taken = step(&corpus, &query, 16, UNBOUNDED, Some(after), None).unwrap();
            assert_eq!(taken.execution.partial_reasons, [], "{ast:?}");
            taken.execution.work_units
        };
        let between = counted.len() as u64 - 2;
        assert_eq!(
            units(counted[0]) - units(counted[counted.len() - 2]),
            between * TALLY_FILE_UNITS,
            "{ast:?}"
        );
    }
}

#[test]
fn tallies_equal_the_reference_on_random_corpora_and_trees() {
    let mut seed = Seed(0x7a11_5eed);
    let pool = pool();
    let mut coverage = Coverage::default();
    let mut trees = 0;
    for corpus in 0..16 {
        let served = Corpus::served(random_corpus(&mut seed));
        // Most random files are longer than the small limit.
        let limit = [24, SearchOptions::default().max_file_bytes][corpus % 2];
        for q in 0..12 {
            let ast = random_tree(&mut seed, 3);
            let Ok(query) = PreparedQuery::new(ast.clone()) else {
                continue;
            };
            compare(
                &served,
                &query,
                limit,
                &mut seed,
                &pool,
                &format!("corpus {corpus} query {q} limit {limit} {ast:?}"),
                &mut coverage,
            );
            trees += 1;
        }
    }
    assert!(
        trees > 150
            && coverage.exact > 20
            && coverage.inexact > 20
            && coverage.text > 40
            && coverage.stopped > 250
            && coverage.inside > 50
            && coverage.no_progress > 300,
        "{trees} trees, {coverage:?}"
    );
}
