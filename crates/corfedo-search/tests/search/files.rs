//! Search against the reference, on the hand-built fixtures and on seeded random
//! corpora with random trees and module rankings, for file and file-name results. The module
//! index holds modules of the fixtures' builds, and the reference takes the ranking that index
//! gives for the query's module text over the search's pinned builds alone; repositories of the
//! read scope that are not pinned are not ranked. Of two loaded builds of a repository the
//! pinned one is searched.
//!
//! Without a stop, a page's hits and keys equal the reference order's slice after the request's
//! position and the page is full unless the order ends; `next` lies at or after the page's last
//! hit, after the position, and before the next hit of the order, and no hit follows a page
//! without `next`. Following `next` from the start returns the whole order once. Under small
//! work budgets the same holds for each page that a search returns, and the pages of the searches
//! that make progress join to the same order; a search that cannot commit a candidate fails with
//! no progress. Both hold with and without a pool of workers that fans out every step over more
//! than one shard; without a stop, a page with workers equals the page without them, its partial
//! reasons and examined artifacts included, and spends at least its work units. Deterministic cases, with each stop located from separately measured work, pin
//! `next` after a full page whose lookahead committed rejections; after a stop inside a check and
//! after a stop inside a later selection pass, for file-name results and for file-match results
//! after a rendered hit; after a stop while a file-match hit is rendered on an inexact tree, which
//! ends at the last rejection; and after a full response, also one whose unsearched texts take
//! part of it. They pin no progress for a stop inside
//! the preparation of the term matchers and for a stop after the first pass when the first row
//! cannot be charged. A position of another result type is rejected.
use crate::common::{
    Seed, budget, builds, fan_out_pool, fixture_with_modules, install, scope, tenant,
};
use crate::engine::random_corpus;
use crate::plan::QueryPlan;
use crate::planner::random_tree;
use crate::support::*;
use corfedo_discovery::{ModuleQuery, ModuleRanking, ModuleStatistics};
use corfedo_discovery::{Segment, index::DiscoverySnapshot};
use corfedo_model::{
    AssignmentRevision, BuildPin, ExecutionBudget, PartialReason, RepositoryId, WorkCancellation,
    WorkMeter,
};
use corfedo_module_extract::{Concept, ModuleIdentity, ModuleMetadata};
use corfedo_search::{
    Cancellation, QueryInput, RankKey, SearchEngine, SearchError, SearchHit, SearchPage,
    SearchPosition, SearchRequest, SearchResult, WorkerPool, order,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Words of module identifiers and concepts.
const MODULE_WORDS: &[&str] = &[
    "retry",
    "budget",
    "token",
    "cache",
    "parser",
    "config",
    "handler",
    "policy",
    "header",
    "tests",
    "generated",
];

/// The repositories of `fixtures`, ascending.
fn repositories(fixtures: &[Fixture]) -> Vec<RepositoryId> {
    let set: BTreeSet<RepositoryId> = fixtures
        .iter()
        .map(|f| f.reference.content().repository_id)
        .collect();
    set.into_iter().collect()
}

/// The file and file-name hits of `page`.
pub(crate) fn file_hits(page: &SearchPage) -> Vec<&SearchHit> {
    page.results
        .iter()
        .map(|r| match r {
            SearchResult::File(hit) => hit,
            SearchResult::Repository(_) => panic!("a file result"),
        })
        .collect()
}

/// The position of a file search of `result_type` at `rank`.
pub(crate) fn file_position(result_type: ResultType, rank: RankKey) -> SearchPosition {
    match result_type {
        ResultType::FileMatch => SearchPosition::FileMatch(rank),
        ResultType::FileName => SearchPosition::FileName(rank),
        ResultType::Repository => panic!("a file result type"),
    }
}

/// The rank key of a file search's `next`.
pub(crate) fn next_rank(page: &SearchPage) -> Option<RankKey> {
    page.next.as_ref().map(|n| match n {
        SearchPosition::FileMatch(rank) | SearchPosition::FileName(rank) => rank.clone(),
        SearchPosition::Repository(_) => panic!("a file position"),
    })
}

/// An engine serving `fixtures`.
fn engine(fixtures: &[Fixture]) -> SearchEngine {
    let engine = SearchEngine::new();
    install(&engine, fixtures, 1);
    engine
}

pub(crate) fn module(
    repository: RepositoryId,
    directory: &str,
    words: Vec<&str>,
) -> ModuleMetadata {
    ModuleMetadata {
        identity: ModuleIdentity {
            repository_id: repository,
            path: directory.into(),
        },
        filenames: vec![],
        identifiers: words.iter().map(|w| (w.to_string(), 3)).collect(),
        imports: vec![],
        import_terms: vec![],
        concepts: words
            .iter()
            .map(|w| Concept {
                name: w.to_string(),
                confidence_millis: 900,
            })
            .collect(),
        file_count: 1,
        source_file_count: 1,
        total_lines: 20,
        symbol_count: 2,
        has_entrypoint: false,
        quality_millis: 500,
        category: "source".into(),
        diagnostics: vec![],
    }
}

/// A module index of the builds `engine` serves, one build per repository, with the modules
/// `modules` gives a repository and the directories of its files.
pub(crate) fn records_index(
    engine: &SearchEngine,
    fixtures: &[Fixture],
    mut modules: impl FnMut(RepositoryId, &BTreeSet<String>) -> Vec<ModuleMetadata>,
) -> DiscoverySnapshot {
    let revision = AssignmentRevision::new(1).unwrap();
    let mut segments = vec![];
    let mut pins = builds(engine);
    pins.sort_by_key(|b| b.repository_id);
    for pin in pins {
        let directories: BTreeSet<String> = fixtures
            .iter()
            .filter(|f| f.reference.content().repository_id == pin.repository_id)
            .flat_map(|f| files(&f.reader))
            .map(|f| f.directory().to_owned())
            .collect();
        let section = corfedo_module_extract::encode_module_index(
            "acme/repo",
            &modules(pin.repository_id, &directories),
        )
        .unwrap();
        // The build's partition 0 with that module index.
        let first = fixtures
            .iter()
            .find(|f| {
                BuildPin::from(f.reference.content()) == pin
                    && f.reference.partition().is_some_and(|p| p.ordinal() == 0)
            })
            .unwrap();
        let partition = first.reference.partition().unwrap();
        let reader = fixture_with_modules(
            first.reference.content().clone(),
            0,
            partition.count(),
            vec![],
            uuid::Uuid::new_v4().to_string().parse().unwrap(),
            section,
        )
        .reader;
        segments.push((revision, Segment::build(reader, |_| Ok(None)).unwrap()));
    }
    DiscoverySnapshot::new(tenant())
        .update(&[], &[], segments)
        .unwrap()
}

/// A module index of the builds `engine` serves: per repository, about two thirds of the
/// directories of its files as modules with one to three random words.
pub(crate) fn module_index(
    engine: &SearchEngine,
    fixtures: &[Fixture],
    seed: &mut Seed,
) -> DiscoverySnapshot {
    records_index(engine, fixtures, |repository, directories| {
        let mut modules = vec![];
        for directory in directories {
            if seed.next(3) == 0 {
                continue;
            }
            let words = (0..1 + seed.next(3))
                .map(|_| seed.pick(MODULE_WORDS))
                .collect();
            modules.push(module(repository, directory, words));
        }
        modules
    })
}

/// The module ranking `index` gives for `query` over the pinned builds `pins` alone, as the
/// search ranks it.
fn ranking(
    index: Option<&DiscoverySnapshot>,
    query: &PreparedQuery,
    pins: &[BuildPin],
) -> Vec<ModuleKey> {
    let Some(index) = index else {
        return vec![];
    };
    let mut meter = WorkMeter::new(
        ExecutionBudget {
            deadline_ms: 60_000,
            max_work_units: UNBOUNDED,
        },
        WorkCancellation::default(),
    )
    .unwrap();
    let module_query = ModuleQuery::new(query.module_text(), query.trait_preference().tests);
    match index
        .pinned(tenant(), pins)
        .unwrap()
        .rank(&module_query, &mut meter)
    {
        ModuleRanking::Ranked(modules) => modules.into_iter().map(|m| m.key).collect(),
        ModuleRanking::Stopped => panic!("an unbounded ranking"),
    }
}

/// One corpus served by an engine, with its module index, the read scope and the pinned builds
/// of its searches.
pub(crate) struct Corpus {
    /// The shards the engine serves.
    pub(crate) fixtures: Vec<Fixture>,
    pub(crate) engine: SearchEngine,
    pub(crate) modules: Option<DiscoverySnapshot>,
    pub(crate) scope: Vec<RepositoryId>,
    pub(crate) pins: Vec<BuildPin>,
}

impl Corpus {
    /// The corpus of `fixtures`: its repositories are the scope and every build is pinned.
    pub(crate) fn served(fixtures: Vec<Fixture>) -> Self {
        let engine = engine(&fixtures);
        Self {
            scope: repositories(&fixtures),
            pins: builds(&engine),
            fixtures,
            engine,
            modules: None,
        }
    }

    /// The corpus of `fixtures` with a random module index when `modules`.
    pub(crate) fn new(fixtures: Vec<Fixture>, seed: &mut Seed, modules: bool) -> Self {
        let mut corpus = Self::served(fixtures);
        if modules {
            corpus.modules = Some(module_index(&corpus.engine, &corpus.fixtures, seed));
        }
        corpus
    }

    /// The shards of the pinned builds.
    pub(crate) fn pinned(&self) -> Vec<&Fixture> {
        self.fixtures
            .iter()
            .filter(|f| self.pins.contains(&BuildPin::from(f.reference.content())))
            .collect()
    }

    /// The reference request of `query` with `options`: the pinned shards and the module ranking
    /// the index gives over the pinned builds.
    pub(crate) fn request<'a>(
        &'a self,
        query: &'a PreparedQuery,
        options: SearchOptions,
    ) -> Request<'a> {
        Request {
            query,
            shards: self.pinned().into_iter().map(|f| &*f.reader).collect(),
            result_type: options.result_type,
            max_file_bytes: options.max_file_bytes,
            modules: ranking(self.modules.as_ref(), query, &self.pins),
        }
    }

    /// The pinned file at `position`.
    pub(crate) fn file(&self, position: &FilePosition) -> (File<'_>, BuildPin) {
        let fixture = self
            .pinned()
            .into_iter()
            .find(|f| {
                f.reference.content().repository_id == position.repository_id
                    && f.reference.partition().unwrap().ordinal() == position.partition
            })
            .unwrap();
        (
            File::new(&fixture.reader, position.file_ordinal),
            BuildPin::from(fixture.reference.content()),
        )
    }

    /// A search of `query` after `after` within `work_units`.
    pub(crate) fn search(
        &self,
        query: &PreparedQuery,
        options: SearchOptions,
        work_units: u64,
        after: Option<SearchPosition>,
    ) -> Result<SearchPage, SearchError> {
        self.search_with(query, options, work_units, after, None)
    }

    /// A search of `query` after `after` within `work_units` with `workers`.
    pub(crate) fn search_with(
        &self,
        query: &PreparedQuery,
        options: SearchOptions,
        work_units: u64,
        after: Option<SearchPosition>,
        workers: Option<&WorkerPool>,
    ) -> Result<SearchPage, SearchError> {
        let ids: Vec<u64> = self.scope.iter().map(|r| r.get()).collect();
        let mut request = SearchRequest::new(scope(&ids), SearchAst::MatchAll);
        request.query = QueryInput::Prepared(query.clone());
        request.options = options;
        request.budget = budget(work_units);
        request.builds = self.pins.clone();
        request.after = after;
        self.engine.search_with_workers(
            self.modules.as_ref(),
            request,
            Cancellation::default(),
            Instant::now() + Duration::from_secs(60),
            workers,
        )
    }
}

/// What the comparisons covered.
#[derive(Default, Debug)]
struct Coverage {
    /// Queries with hits whose candidate sets are exact, and not exact.
    exact: usize,
    inexact: usize,
    /// Hits on pages, and those with a module rank.
    hits: usize,
    module_ranked: usize,
    /// Searches whose selection ran more than one pass.
    passes: usize,
    /// Pages a stop ended, and those of them with a hit.
    stopped: usize,
    stopped_hits: usize,
    /// Searches that failed with no progress.
    no_progress: usize,
}

/// Whether a stop ended the search's page.
pub(crate) fn stopped(page: &SearchPage) -> bool {
    page.execution.partial_reasons.iter().any(|r| {
        matches!(
            r,
            PartialReason::WorkLimit
                | PartialReason::Deadline
                | PartialReason::Cancelled
                | PartialReason::OutputTruncated
        )
    })
}

/// The largest work budget.
pub(crate) const UNBOUNDED: u64 = 4 << 30;

/// A pool on which every step with more than one shard fans out, and the workers it granted.
fn counting_pool() -> (WorkerPool, Arc<AtomicUsize>) {
    let granted = Arc::new(AtomicUsize::new(0));
    let counter = granted.clone();
    let pool = fan_out_pool(
        4,
        Box::new(move || {
            counter.fetch_add(1, Ordering::AcqRel);
            Some(Box::new(()) as Box<dyn Send>)
        }),
    );
    (pool, granted)
}

/// Follows `next` from the start for `query` over `corpus` with `options` and `workers` and
/// compares every page and the joined pages with the reference. With `seed`, each search runs
/// within a random part of the work the unbounded search at its position spends, the budget
/// doubling after a search without progress until one makes progress. Without `seed`, a page with
/// workers equals the page without them and spends at least its work.
fn follow(
    corpus: &Corpus,
    query: &PreparedQuery,
    options: SearchOptions,
    mut seed: Option<&mut Seed>,
    workers: Option<&WorkerPool>,
    case: &str,
    coverage: &mut Coverage,
) {
    let projection = match options.result_type {
        ResultType::FileMatch => FILE_MATCH,
        ResultType::FileName => FILE_NAME,
        ResultType::Repository => unreachable!(),
    };
    let expected = search(&corpus.request(query, options));
    let expected = expected.hits();
    let pinned = corpus.pinned();
    let shards = pinned.len() as u64;
    let candidates: usize = pinned.iter().map(|f| f.reader.file_count() as usize).sum();
    let mut after: Option<RankKey> = None;
    let mut joined: Vec<Vec<u8>> = vec![];
    for searches in 0.. {
        // Each search commits a candidate, and the corpus has fewer than that many files.
        assert!(searches <= candidates, "{case}: searches without an end");
        let position = after.as_ref().map(|a| order::ranked(projection, a));
        let at = after.clone().map(|a| file_position(options.result_type, a));
        let page = match seed.as_deref_mut() {
            None => {
                let page = corpus
                    .search_with(query, options, UNBOUNDED, at.clone(), workers)
                    .unwrap();
                if workers.is_some() {
                    let alone = corpus.search(query, options, UNBOUNDED, at).unwrap();
                    assert_eq!(page.results, alone.results, "{case}: the page with workers");
                    assert_eq!(page.next, alone.next, "{case}: next with workers");
                    let (pooled, alone) = (&page.execution, &alone.execution);
                    assert_eq!(pooled.partial_reasons, alone.partial_reasons, "{case}");
                    assert_eq!(
                        pooled.artifacts_examined, alone.artifacts_examined,
                        "{case}"
                    );
                    assert!(
                        pooled.work_units >= alone.work_units,
                        "{case}: work with workers"
                    );
                }
                page
            }
            Some(seed) => {
                let full = corpus
                    .search_with(query, options, UNBOUNDED, at.clone(), workers)
                    .unwrap()
                    .execution
                    .work_units;
                // A third of the searches run within any part of that work, a third within its
                // second half and a third within its last 400 units, where the page's rows are
                // charged.
                let least = match seed.next(3) {
                    0 => 0,
                    1 => full / 2,
                    _ => full.saturating_sub(400),
                };
                let mut units = least + 1 + seed.next((full - least) as usize) as u64;
                loop {
                    match corpus.search_with(query, options, units, at.clone(), workers) {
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
        coverage.stopped_hits += usize::from(stop && !page.results.is_empty());
        coverage.passes += usize::from(page.execution.artifacts_examined > shards);
        let start = expected.partition_point(|h| position.as_ref().is_some_and(|p| h.key <= *p));
        let hits = file_hits(&page);
        let keys: Vec<Vec<u8>> = hits
            .iter()
            .map(|h| order::ranked(projection, &h.rank))
            .collect();
        let end = start + keys.len();
        assert!(end <= expected.len(), "{case}: more hits than the order");
        let slice: Vec<Vec<u8>> = expected[start..end].iter().map(|h| h.key.clone()).collect();
        assert_eq!(keys, slice, "{case}: the page after {position:?}");
        if !stop {
            assert_eq!(
                keys.len(),
                options.page_size.min(expected.len() - start),
                "{case}: a page without a stop is full unless the order ends"
            );
        }
        for (hit, want) in hits.iter().zip(&expected[start..end]) {
            let (file, build) = corpus.file(&want.position);
            assert_eq!(hit.file.path.as_str(), file.path, "{case}");
            assert_eq!(hit.language, file.language, "{case}");
            assert_eq!(hit.file.build, build, "{case}: the pinned build");
            coverage.module_ranked += usize::from(want.module_rank < MODULE_DEPTH as u32);
        }
        coverage.hits += keys.len();
        joined.extend(keys.iter().cloned());
        if let Some(next) = &page.next {
            let rank = next_rank(&page).unwrap();
            assert_eq!(
                *next,
                file_position(options.result_type, rank),
                "{case}: next names the result type"
            );
        }
        let Some(rank) = next_rank(&page) else {
            assert_eq!(
                end,
                expected.len(),
                "{case}: a hit follows a page without next"
            );
            break;
        };
        let next = order::ranked(projection, &rank);
        match (keys.last(), &position) {
            (Some(last), _) => assert!(next >= *last, "{case}: next before the last hit"),
            (None, Some(position)) => assert!(next > *position, "{case}: next without progress"),
            (None, None) => {}
        }
        if let Some(hit) = expected.get(end) {
            assert!(next < hit.key, "{case}: next at or after the next hit");
        }
        after = Some(rank);
    }
    let all: Vec<Vec<u8>> = expected.iter().map(|h| h.key.clone()).collect();
    assert_eq!(joined, all, "{case}: the joined pages");
    let exact = QueryPlan::from_prepared(query.clone())
        .unwrap()
        .exact_sets();
    if !expected.is_empty() {
        coverage.exact += usize::from(exact);
        coverage.inexact += usize::from(!exact);
    }
}

pub(crate) fn options(
    result_type: ResultType,
    page_size: usize,
    max_file_bytes: usize,
) -> SearchOptions {
    SearchOptions {
        result_type,
        page_size,
        max_file_bytes,
        ..SearchOptions::default()
    }
}

/// Follows every page size and result type for `query`, unbounded and, with `seed`, under
/// budgets, without workers and with `pool`.
fn compare(
    corpus: &Corpus,
    query: &PreparedQuery,
    max_file_bytes: usize,
    seed: &mut Seed,
    pool: &WorkerPool,
    case: &str,
    coverage: &mut Coverage,
) {
    for workers in [None, Some(pool)] {
        let case = format!("{case} workers {}", workers.is_some());
        for result_type in [ResultType::FileMatch, ResultType::FileName] {
            for page_size in [1, 2, 5] {
                let options = options(result_type, page_size, max_file_bytes);
                let case = format!("{case} {result_type:?} page {page_size}");
                follow(corpus, query, options, None, workers, &case, coverage);
            }
        }
        let page_size = [1, 2, 5][seed.next(3)];
        let options = options(ResultType::FileMatch, page_size, max_file_bytes);
        let case = format!("{case} page {page_size} under budgets");
        follow(corpus, query, options, Some(seed), workers, &case, coverage);
    }
}

#[test]
fn pages_equal_the_reference_on_the_hand_built_fixtures() {
    use crate::evaluator::{caches, handlers, parsers, retries};
    let mut seed = Seed(0x57e9);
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
    // The budgets draw from their own seed, so the corpora do not depend on the work units.
    let mut budgets = Seed(0x57ea);
    let (pool, granted) = counting_pool();
    let mut coverage = Coverage::default();
    for (i, (fixtures, queries)) in cases.into_iter().enumerate() {
        let corpus = Corpus::new(fixtures, &mut seed, true);
        for (j, ast) in queries.iter().enumerate() {
            for limit in [16, SearchOptions::default().max_file_bytes] {
                compare(
                    &corpus,
                    &prepare(ast.clone()),
                    limit,
                    &mut budgets,
                    &pool,
                    &format!("fixture {i} query {j} limit {limit}"),
                    &mut coverage,
                );
            }
        }
    }
    assert!(
        coverage.exact > 0 && coverage.inexact > 0 && coverage.module_ranked > 0,
        "{coverage:?}"
    );
    assert!(granted.load(Ordering::Acquire) > 0, "the steps fan out");
}

/// One repository whose shards a thread scores in turn: a large shard where most files carry
/// the terms, a small one, a large one where other files and other terms carry them, and one
/// without a candidate. The thread's buffers hold each shard's candidates after a shard of
/// another size and other evidence, and the pages equal the reference.
#[test]
fn pages_equal_the_reference_over_shards_of_other_sizes_and_evidence() {
    use corfedo_extract::SymbolType;
    let declared = |path: &str, content: &str, name: &str, kind| {
        let mut f = file(path, content);
        let start = content.find(name).unwrap() as u32;
        f.symbols = vec![symbol(&f, name, kind, start, start + name.len() as u32)];
        f
    };
    let large = |tag: &str, every: usize| -> Vec<FileInput> {
        (0..90)
            .map(|i| {
                let path = format!("src/{tag}/RetryPolicy{i:02}.rs");
                match i % every {
                    0 => declared(
                        &path,
                        "struct RetryPolicy; retry budget\n",
                        "RetryPolicy",
                        SymbolType::Struct,
                    ),
                    1 => file(&path, "RetryPolicy retry RetryPolicy\n"),
                    2 => declared(
                        &path,
                        "class RetryPolicy { budget }\n",
                        "RetryPolicy",
                        SymbolType::Class,
                    ),
                    3 => file(&format!("docs/{tag}{i:02}.md"), "budget budget budget\n"),
                    _ => file(&format!("lib/{tag}{i:02}.rs"), "nothing here\n"),
                }
            })
            .collect()
    };
    let fixtures = repository(
        41,
        vec![
            large("a", 4),
            vec![
                file("src/one.rs", "retry\n"),
                file("src/two.rs", "budget RetryPolicy\n"),
            ],
            large("b", 7),
            vec![file("src/none.rs", "nothing\n")],
        ],
    );
    let mut seed = Seed(0x5107);
    let corpus = Corpus::new(fixtures, &mut seed, true);
    let (pool, _) = counting_pool();
    let mut coverage = Coverage::default();
    for (q, ast) in [
        text("RetryPolicy retry budget"),
        text("retry budget"),
        literal_query("RetryPolicy"),
    ]
    .into_iter()
    .enumerate()
    {
        compare(
            &corpus,
            &prepare(ast),
            SearchOptions::default().max_file_bytes,
            &mut seed,
            &pool,
            &format!("query {q}"),
            &mut coverage,
        );
    }
    assert!(coverage.hits > 100, "{coverage:?}");
}

#[test]
fn pages_equal_the_reference_on_random_corpora_trees_and_module_rankings() {
    let mut seed = Seed(0x5e1ec7);
    let (pool, granted) = counting_pool();
    let mut coverage = Coverage::default();
    let mut trees = 0;
    for corpus in 0..16 {
        let fixtures = random_corpus(&mut seed);
        let index = corpus % 4 != 3;
        let served = Corpus::new(fixtures, &mut seed, index);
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
            && coverage.hits > 2000
            && coverage.module_ranked > 50
            && coverage.passes > 20
            && coverage.stopped_hits > 40
            && coverage.no_progress > 20,
        "{trees} trees, {coverage:?}"
    );
    assert!(granted.load(Ordering::Acquire) > 0, "the steps fan out");
}

#[test]
fn a_search_that_cannot_commit_a_candidate_makes_no_progress() {
    let mut seed = Seed(1);
    let corpus = Corpus::new(crate::evaluator::retries(), &mut seed, false);
    let query = prepare(text("retry budget"));
    let options = options(
        ResultType::FileMatch,
        1,
        SearchOptions::default().max_file_bytes,
    );
    for units in [1, 8, 64] {
        match corpus.search(&query, options, units, None) {
            Err(SearchError::NoProgress(stop)) => {
                assert_eq!(stop.reason, PartialReason::WorkLimit);
                assert!(stop.execution.work_units <= units);
            }
            other => panic!("{units} units: {other:?}"),
        }
    }
    // A search after the last hit returns no hit and ends the results.
    let first = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    let mut last = first
        .results
        .last()
        .map(|r| r.position(options.result_type));
    let mut after = first.next;
    while let Some(position) = after {
        let page = corpus
            .search(&query, options, UNBOUNDED, Some(position.clone()))
            .unwrap();
        last = page
            .results
            .last()
            .map(|r| r.position(options.result_type))
            .or(last);
        after = page.next;
    }
    let page = corpus.search(&query, options, UNBOUNDED, last).unwrap();
    assert!(page.results.is_empty() && page.next.is_none());
}

#[test]
fn a_position_of_another_result_type_is_rejected() {
    let mut seed = Seed(2);
    let corpus = Corpus::new(crate::evaluator::retries(), &mut seed, false);
    let max = SearchOptions::default().max_file_bytes;
    let query = prepare(text("retry"));
    let first = |result_type| {
        let page = corpus
            .search(&query, options(result_type, 1, max), UNBOUNDED, None)
            .unwrap();
        page.results[0].position(result_type)
    };
    let (file_match, file_name) = (first(ResultType::FileMatch), first(ResultType::FileName));
    assert!(
        matches!(file_match, SearchPosition::FileMatch(_)),
        "{file_match:?}"
    );
    assert!(
        matches!(file_name, SearchPosition::FileName(_)),
        "{file_name:?}"
    );
    let repository = |relevance| {
        SearchPosition::Repository(corfedo_search::RepositoryRank {
            relevance,
            identity: repo(1),
        })
    };
    let search = |result_type, position| {
        corpus.search(
            &query,
            options(result_type, 1, max),
            UNBOUNDED,
            Some(position),
        )
    };
    for (result_type, position) in [
        (ResultType::FileMatch, file_match.clone()),
        (ResultType::FileName, file_name.clone()),
        (ResultType::Repository, repository(0)),
    ] {
        assert!(search(result_type, position).is_ok(), "{result_type:?}");
    }
    for (result_type, position) in [
        (ResultType::FileName, file_match.clone()),
        (ResultType::FileMatch, file_name.clone()),
        (ResultType::Repository, file_match),
        (ResultType::Repository, file_name),
        (ResultType::FileMatch, repository(0)),
        (ResultType::FileName, repository(0)),
        (ResultType::Repository, repository(1)),
    ] {
        assert!(
            matches!(search(result_type, position), Err(SearchError::Invalid(_))),
            "{result_type:?}"
        );
    }
}

#[test]
fn the_module_ranking_covers_the_pinned_builds_alone() {
    let fixtures: Vec<Fixture> = [
        repository(
            1,
            vec![vec![
                file("src/retry.rs", "retry budget\n"),
                file("lib/budget.rs", "budget retry retry\n"),
                file("docs/notes.md", "nothing\n"),
            ]],
        ),
        repository(2, vec![vec![file("src/retry.rs", "retry budget\n")]]),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut corpus = Corpus::served(fixtures);
    corpus.modules = Some(records_index(
        &corpus.engine,
        &corpus.fixtures,
        |repository, _| match repository.get() {
            1 => vec![
                module(repository, "src", vec!["retry"]),
                module(repository, "lib", vec!["budget"]),
            ],
            _ => vec![module(repository, "src", vec!["retry", "budget", "retry"])],
        },
    ));
    // Only repository 1 is pinned; the scope holds both.
    let both = corpus.pins.clone();
    corpus.pins.retain(|b| b.repository_id == repo(1));
    let query = prepare(text("retry budget"));
    let scoped = ranking(corpus.modules.as_ref(), &query, &both);
    let pinned = ranking(corpus.modules.as_ref(), &query, &corpus.pins);
    assert!(
        scoped.iter().any(|m| m.repository_id == repo(2)),
        "{scoped:?}"
    );
    assert!(
        pinned.iter().all(|m| m.repository_id == repo(1)),
        "{pinned:?}"
    );
    let mut coverage = Coverage::default();
    for result_type in [ResultType::FileMatch, ResultType::FileName] {
        for page_size in [1, 2, 5] {
            let options = options(
                result_type,
                page_size,
                SearchOptions::default().max_file_bytes,
            );
            follow(
                &corpus,
                &query,
                options,
                None,
                None,
                &format!("{result_type:?} page {page_size}"),
                &mut coverage,
            );
        }
    }
    assert!(coverage.module_ranked > 0, "{coverage:?}");
}

/// A pinned build whose partition 0 the module index does not hold fails a search that ranks
/// modules and both ranking rounds with missing builds before any work is spent: also under a
/// budget of one unit, which funds no query preparation.
#[test]
fn a_pinned_build_missing_from_the_module_index_fails_the_module_ranking() {
    let files = |id| repository(id, vec![vec![file("src/retry.rs", "retry budget\n")]]);
    let mut corpus = Corpus::served([files(1), files(2)].into_iter().flatten().collect());
    // The module index holds repository 1's partition 0 alone.
    let one = Corpus::served(files(1));
    corpus.modules = Some(records_index(
        &one.engine,
        &one.fixtures,
        |repository, _| vec![module(repository, "src", vec!["retry"])],
    ));
    let query = prepare(text("retry budget"));
    let options = options(
        ResultType::FileMatch,
        10,
        SearchOptions::default().max_file_bytes,
    );
    let mut request = SearchRequest::new(scope(&[1, 2]), SearchAst::MatchAll);
    request.query = QueryInput::Prepared(query.clone());
    request.builds = corpus.pins.clone();
    let index = corpus.modules.as_ref().unwrap();
    let module_query = ModuleQuery::new(query.module_text(), query.trait_preference().tests);
    let deadline = Instant::now() + Duration::from_secs(60);
    let rounds = |request: &SearchRequest| {
        let statistics = corpus.engine.module_statistics(
            index,
            request,
            &module_query,
            Cancellation::default(),
            deadline,
        );
        let candidates = corpus.engine.module_candidates(
            index,
            request,
            &module_query,
            &ModuleStatistics::default(),
            Cancellation::default(),
            deadline,
        );
        (statistics.map(|_| ()), candidates.map(|_| ()))
    };
    for units in [UNBOUNDED, 1] {
        assert!(matches!(
            corpus.search(&query, options, units, None),
            Err(SearchError::MissingBuilds)
        ));
        request.budget = budget(units);
        assert!(matches!(
            rounds(&request),
            (
                Err(SearchError::MissingBuilds),
                Err(SearchError::MissingBuilds)
            )
        ));
    }
    // Pinned alone, repository 1 is ranked, and one unit funds no step.
    corpus.pins.retain(|b| b.repository_id == repo(1));
    request.builds = corpus.pins.clone();
    let page = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    assert!(!page.results.is_empty());
    request.budget = budget(UNBOUNDED);
    assert!(rounds(&request).0.is_ok());
    assert!(matches!(
        corpus.search(&query, options, 1, None),
        Err(SearchError::NoProgress(_))
    ));
    request.budget = budget(1);
    assert!(matches!(
        rounds(&request),
        (
            Err(SearchError::NoProgress(_)),
            Err(SearchError::NoProgress(_))
        )
    ));
}

/// The reference key under `projection` of the file at `path` of repository 1 of `fixtures`,
/// one build, for `query` without a module ranking, whether the file is a hit or not.
fn key_of(fixtures: &[Fixture], query: &PreparedQuery, projection: u8, path: &str) -> Vec<u8> {
    let terms = query.ranking_terms();
    let factors = factors(terms, &statistics(terms, &readers(fixtures)));
    let file = at(fixtures, 1, path);
    let evidence: Vec<Evidence> = terms.iter().map(|t| evidence(t, &file)).collect();
    let score = score(
        &factors,
        &evidence,
        prior(file.traits, query.trait_preference()),
        None,
    );
    order_key(
        projection,
        relevance(score),
        MODULE_DEPTH as u32,
        &file.position,
    )
}

/// Repository 1 in two partitions: `a/retry.rs` and `z/last.rs` hold `retry budget`, and the
/// rejections `r/r{k}.rs` hold every quadgram of it but not the phrase, and `retry` `k + 1`
/// times, for `k` in `rejections`. For `retry` AND the phrase `retry budget`, the order of
/// candidates is `a/retry.rs`, the rejections by descending `k`, then `z/last.rs`.
fn frontier(rejections: std::ops::RangeInclusive<usize>) -> Vec<Fixture> {
    let mut parts = vec![vec![file("a/retry.rs", "retry budget\n")], vec![]];
    for k in rejections {
        let content = format!("retry budge\nbudget{}\n", " retry".repeat(k));
        parts[k % 2].push(file(&format!("r/r{k}.rs"), &content));
    }
    parts[1].push(file("z/last.rs", "retry budget\n"));
    repository(1, parts)
}

fn phrase_query() -> PreparedQuery {
    prepare(and(vec![text("retry"), literal_query("retry budget")]))
}

#[test]
fn next_after_a_full_page_is_the_last_rejection_its_lookahead_committed() {
    let max = SearchOptions::default().max_file_bytes;
    let query = phrase_query();
    // A pass keeps 8 ranks for one place, so it keeps every candidate: after `a/retry.rs` the
    // search rejects r6 to r2 and ends at `z/last.rs` without committing it.
    let corpus = Corpus::served(frontier(2..=6));
    let page = corpus
        .search(
            &query,
            options(ResultType::FileMatch, 1, max),
            UNBOUNDED,
            None,
        )
        .unwrap();
    assert_eq!(page.results.len(), 1);
    assert_eq!(file_hits(&page)[0].file.path.as_str(), "a/retry.rs");
    let next = order::ranked(FILE_MATCH, &next_rank(&page).unwrap());
    assert_eq!(
        next,
        key_of(&corpus.fixtures, &query, FILE_MATCH, "r/r2.rs")
    );
    // With more candidates than the pass keeps, the full page ends where the kept ranks end:
    // at r9, the seventh rejection.
    let corpus = Corpus::served(frontier(2..=15));
    let page = corpus
        .search(
            &query,
            options(ResultType::FileMatch, 1, max),
            UNBOUNDED,
            None,
        )
        .unwrap();
    assert_eq!(page.results.len(), 1);
    let next = order::ranked(FILE_MATCH, &next_rank(&page).unwrap());
    assert_eq!(
        next,
        key_of(&corpus.fixtures, &query, FILE_MATCH, "r/r9.rs")
    );
}

#[test]
fn passes_after_the_first_grow_from_the_hit_rate() {
    // One shard of 1,000 candidates of [`phrase_query`] in path order, every one with `retry`
    // twice and `budget` once, so their scores are equal; every 50th file holds the phrase, the
    // others every quadgram of it but not the phrase, rejected by their checks.
    let files = (0..1000)
        .map(|i| {
            let content = if i % 50 == 0 {
                "retry budget\nretry\n"
            } else {
                "retry budge\nbudget retry\n"
            };
            file(&format!("src/f{i:04}.rs"), content)
        })
        .collect();
    let corpus = Corpus::served(repository(1, vec![files]));
    let query = phrase_query();
    let paths: Vec<String> = (0..1000).map(|i| format!("src/f{i:04}.rs")).collect();
    let keys: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| key_of(&corpus.fixtures, &query, FILE_MATCH, p))
        .collect();
    assert!(keys.is_sorted(), "candidates in path order");
    let max = SearchOptions::default().max_file_bytes;
    let options = options(ResultType::FileMatch, 5, max);
    let page = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    let hits: Vec<&str> = file_hits(&page)
        .iter()
        .map(|h| h.file.path.as_str())
        .collect();
    assert_eq!(
        hits,
        [
            "src/f0000.rs",
            "src/f0050.rs",
            "src/f0100.rs",
            "src/f0150.rs",
            "src/f0200.rs"
        ]
    );
    // The page and the one more hit that shows another follows are the candidates 0 to 250.
    // Doubling keeps 24, 48, 96 and 192 ranks, 360 in all: four passes. Here the first pass keeps
    // 24 and finds one hit, so the second keeps max(2 * 24, 2 * ceil(5 * 24 / 1)) = 240: 264 in
    // all, two passes, one examination of the shard each.
    assert_eq!(page.execution.artifacts_examined, 2, "two passes");
    // Every page and `next` equal the reference's.
    let mut coverage = Coverage::default();
    follow(
        &corpus,
        &query,
        options,
        None,
        None,
        "every 50th a hit",
        &mut coverage,
    );
    assert_eq!(coverage.hits, 20, "{coverage:?}");
}

/// The work units of checking the file at `path` of `fixtures` for `query`, in its shard's
/// context after the shard's candidates, as a search checks a kept candidate.
fn check_units(fixtures: &[Fixture], query: &PreparedQuery, path: &str) -> u64 {
    let plan = QueryPlan::from_prepared(query.clone()).unwrap();
    let unbounded = || WorkMeter::new(budget(UNBOUNDED), WorkCancellation::default()).unwrap();
    for fixture in fixtures {
        let reader = &fixture.reader;
        let Some(ordinal) = (0..reader.file_count()).find(|o| reader.file(*o).path() == path)
        else {
            continue;
        };
        let mut context = plan.shard_context(reader);
        plan.candidates(&mut context, &mut unbounded()).unwrap();
        let mut work = unbounded();
        let max = SearchOptions::default().max_file_bytes;
        plan.file_evaluator(&mut context, ordinal, max, false)
            .evaluate(&mut work)
            .unwrap();
        return work.summary().work_units;
    }
    panic!("{path}");
}

/// The work units of a hit's row at `path`.
fn row_units(path: &str) -> u64 {
    (path.len() + "rust".len() + corfedo_search::HIT_OVERHEAD_BYTES) as u64
}

/// The candidates of `frontier(2..=15)` for [`phrase_query`] in rank order: `a/retry.rs`, the
/// rejections by descending `k`, then `z/last.rs`.
fn candidates() -> Vec<String> {
    std::iter::once("a/retry.rs".to_owned())
        .chain((2..=15).rev().map(|k| format!("r/r{k}.rs")))
        .chain(["z/last.rs".to_owned()])
        .collect()
}

/// The first page's file-name hits' paths and `next` as a key within `units`.
fn first_page(
    corpus: &Corpus,
    query: &PreparedQuery,
    options: SearchOptions,
    units: u64,
) -> (Vec<String>, Vec<u8>, u64) {
    let page = corpus.search(query, options, units, None).unwrap();
    (
        file_hits(&page)
            .iter()
            .map(|h| h.file.path.as_str().to_owned())
            .collect(),
        order::ranked(FILE_NAME, &next_rank(&page).unwrap()),
        page.execution.artifacts_examined,
    )
}

/// The work of [`phrase_query`]'s first file-name search over `frontier(2..=15)` up to the end of
/// its first selection pass: an unbounded search of five places, whose one pass keeps every
/// candidate, less its checks and its two rows.
fn selected_units(corpus: &Corpus, query: &PreparedQuery) -> u64 {
    let options = options(
        ResultType::FileName,
        5,
        SearchOptions::default().max_file_bytes,
    );
    let full = corpus.search(query, options, UNBOUNDED, None).unwrap();
    assert_eq!(full.execution.artifacts_examined, 2, "one pass");
    full.execution.work_units
        - checks(&corpus.fixtures, query, &candidates())
        - row_units("a/retry.rs")
        - row_units("z/last.rs")
}

/// The work of checking the files at `paths`.
fn checks(fixtures: &[Fixture], query: &PreparedQuery, paths: &[String]) -> u64 {
    paths.iter().map(|p| check_units(fixtures, query, p)).sum()
}

#[test]
fn a_stop_inside_a_check_ends_the_page_at_the_last_committed_rejection() {
    let query = phrase_query();
    let corpus = Corpus::served(frontier(2..=15));
    let fixtures = &corpus.fixtures;
    // File-name results, whose hits are not rendered: a hit's work is its check and its row.
    let options = options(
        ResultType::FileName,
        5,
        SearchOptions::default().max_file_bytes,
    );
    let order = candidates();
    // When the check of r14 starts: the pass, `a/retry.rs` checked and added, r15 checked.
    let start = selected_units(&corpus, &query)
        + checks(fixtures, &query, &order[..2])
        + row_units("a/retry.rs");
    let key = |path| key_of(fixtures, &query, FILE_NAME, path);
    let a = vec!["a/retry.rs".to_owned()];
    let (paths, next, _) = first_page(&corpus, &query, options, start - 1);
    assert_eq!(
        (paths, next),
        (a.clone(), key("a/retry.rs")),
        "inside the check of r15"
    );
    for units in start..start + check_units(fixtures, &query, "r/r14.rs") {
        let (paths, next, _) = first_page(&corpus, &query, options, units);
        assert_eq!(
            (paths, next),
            (a.clone(), key("r/r15.rs")),
            "{units} units: inside the check of r14"
        );
    }
}

#[test]
fn a_stop_inside_a_later_pass_discards_it_and_ends_at_the_last_commit() {
    let query = phrase_query();
    let corpus = Corpus::served(frontier(2..=15));
    let fixtures = &corpus.fixtures;
    // Two places: the first pass keeps 12 ranks, `a/retry.rs` and r15 to r5; the second pass
    // selects after r5 and keeps r4 and r2 in the first shard before it reads the second.
    // File-name results, whose hits are not rendered: a hit's work is its check and its row.
    let options = options(
        ResultType::FileName,
        2,
        SearchOptions::default().max_file_bytes,
    );
    let order = candidates();
    let full = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    assert_eq!(full.execution.artifacts_examined, 4, "two passes");
    // A pass scores every candidate whatever it keeps, so the second pass is the work this search
    // spends beyond the search of one pass.
    let selected = selected_units(&corpus, &query);
    let pass = full.execution.work_units
        - selected
        - checks(fixtures, &query, &order)
        - row_units("a/retry.rs")
        - row_units("z/last.rs");
    let begun = selected + checks(fixtures, &query, &order[..12]) + row_units("a/retry.rs");
    let key = key_of(fixtures, &query, FILE_NAME, "r/r5.rs");
    for units in begun..begun + pass {
        let (paths, next, examined) = first_page(&corpus, &query, options, units);
        assert_eq!(paths, ["a/retry.rs"], "{units} units");
        assert_eq!(next, key, "{units} units: inside the second pass");
        assert!(examined > 2, "{units} units: the second pass started");
    }
    // One unit short of its end, the second pass is in its second shard, after the first kept
    // its ranks.
    let (_, _, examined) = first_page(&corpus, &query, options, begun + pass - 1);
    assert_eq!(examined, 4);
}

#[test]
fn a_stop_after_scoring_before_the_first_commit_makes_no_progress() {
    let corpus = Corpus::served(frontier(2..=15));
    let query = prepare(text("retry"));
    let options = options(
        ResultType::FileName,
        1,
        SearchOptions::default().max_file_bytes,
    );
    // The candidate sets are exact and file names are not rendered: after the pass the search's
    // only work is the first row.
    let full = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    assert_eq!(file_hits(&full)[0].file.path.as_str(), "a/retry.rs");
    let row = ("a/retry.rs".len() + "rust".len() + corfedo_search::HIT_OVERHEAD_BYTES) as u64;
    match corpus.search(&query, options, full.execution.work_units - 1, None) {
        Err(SearchError::NoProgress(stop)) => {
            assert_eq!(stop.reason, PartialReason::WorkLimit);
            assert_eq!(stop.execution.work_units, full.execution.work_units - row);
            assert_eq!(stop.execution.artifacts_examined, 2, "the pass ended");
        }
        other => panic!("{other:?}"),
    }
}

/// The preparation units of the form table of `query`'s ranking terms: 32 for the searcher of
/// each distinct content form, under its case rule, and one per byte of the form.
fn matcher_units(query: &PreparedQuery) -> u64 {
    let mut forms: Vec<(String, bool)> = vec![];
    for term in query
        .ranking_terms()
        .iter()
        .map(crate::plan::tokens::TermForms::new)
    {
        for form in term.content() {
            let exact = term.case_sensitive() || !form.bytes().any(|b| b.is_ascii_alphabetic());
            let text = if exact {
                form.clone()
            } else {
                form.to_ascii_lowercase()
            };
            if !forms.contains(&(text.clone(), exact)) {
                forms.push((text, exact));
            }
        }
    }
    forms.iter().map(|(f, _)| 32 + f.len() as u64).sum()
}

/// The work units of capturing the ranges of the file at `path` of `fixtures`, a hit of
/// `query`, after its check, in its shard's context after the shard's candidates.
fn capture_units(fixtures: &[Fixture], query: &PreparedQuery, path: &str) -> u64 {
    let plan = QueryPlan::from_prepared(query.clone()).unwrap();
    let unbounded = || WorkMeter::new(budget(UNBOUNDED), WorkCancellation::default()).unwrap();
    for fixture in fixtures {
        let reader = &fixture.reader;
        let Some(ordinal) = (0..reader.file_count()).find(|o| reader.file(*o).path() == path)
        else {
            continue;
        };
        let mut context = plan.shard_context(reader);
        plan.candidates(&mut context, &mut unbounded()).unwrap();
        let max = SearchOptions::default().max_file_bytes;
        let mut evaluator = plan.file_evaluator(&mut context, ordinal, max, true);
        assert_eq!(evaluator.evaluate(&mut unbounded()), Some(true), "{path}");
        let mut work = unbounded();
        let mut ranges = vec![];
        let limit = crate::reference::RENDER_RANGES;
        assert_eq!(evaluator.capture(limit, &mut ranges, &mut work), Some(true));
        return work.summary().work_units;
    }
    panic!("{path}");
}

/// The work a file-match search of one place spends beyond a file-name search of one place,
/// less the preparation of its form table: the capture, the rendering and the content-match
/// bytes of the row of its hit at `path`, measured on those two searches.
pub(crate) fn rendered_units(corpus: &Corpus, query: &PreparedQuery, path: &str) -> u64 {
    let max = SearchOptions::default().max_file_bytes;
    let work = |result_type| {
        let page = corpus
            .search(query, options(result_type, 1, max), UNBOUNDED, None)
            .unwrap();
        assert_eq!(file_hits(&page)[0].file.path.as_str(), path);
        page.execution.work_units
    };
    work(ResultType::FileMatch) - work(ResultType::FileName) - matcher_units(query)
}

/// The work of one selection pass of [`phrase_query`] over `frontier(2..=15)`: the second pass
/// of a file-name search of two places beyond the search of one pass. A pass scores every
/// candidate whatever it keeps.
fn pass_units(corpus: &Corpus, query: &PreparedQuery) -> u64 {
    let options = options(
        ResultType::FileName,
        2,
        SearchOptions::default().max_file_bytes,
    );
    let full = corpus.search(query, options, UNBOUNDED, None).unwrap();
    assert_eq!(full.execution.artifacts_examined, 4, "two passes");
    full.execution.work_units
        - selected_units(corpus, query)
        - checks(&corpus.fixtures, query, &candidates())
        - row_units("a/retry.rs")
        - row_units("z/last.rs")
}

/// The work of adding `a/retry.rs`, the first candidate of `frontier(2..=15)` for
/// [`phrase_query`], to a file-match page: its check, capture, rendering and row.
fn added_units(corpus: &Corpus, query: &PreparedQuery) -> u64 {
    check_units(&corpus.fixtures, query, "a/retry.rs")
        + rendered_units(corpus, query, "a/retry.rs")
        + row_units("a/retry.rs")
}

/// The paths of a file-match page and its `next` as a key.
fn file_match_page(page: &SearchPage) -> (Vec<String>, Vec<u8>) {
    (
        file_hits(page)
            .iter()
            .map(|h| h.file.path.as_str().to_owned())
            .collect(),
        order::ranked(FILE_MATCH, &next_rank(page).unwrap()),
    )
}

#[test]
fn a_file_match_stop_inside_a_later_check_ends_the_page_at_the_last_committed_candidate() {
    let query = phrase_query();
    let corpus = Corpus::served(frontier(2..=15));
    let fixtures = &corpus.fixtures;
    let options = options(
        ResultType::FileMatch,
        5,
        SearchOptions::default().max_file_bytes,
    );
    // When the check of r14 starts: the pass, the term matchers, `a/retry.rs` checked,
    // captured, rendered and added, r15 checked. The tree has no `OR`, so a check's work does
    // not depend on whether it captures.
    let start = selected_units(&corpus, &query)
        + matcher_units(&query)
        + added_units(&corpus, &query)
        + check_units(fixtures, &query, "r/r15.rs");
    let key = |path| key_of(fixtures, &query, FILE_MATCH, path);
    let a = vec!["a/retry.rs".to_owned()];
    let page = |units| file_match_page(&corpus.search(&query, options, units, None).unwrap());
    assert_eq!(
        page(start - 1),
        (a.clone(), key("a/retry.rs")),
        "inside the check of r15"
    );
    for units in start..start + check_units(fixtures, &query, "r/r14.rs") {
        assert_eq!(
            page(units),
            (a.clone(), key("r/r15.rs")),
            "{units} units: inside the check of r14"
        );
    }
}

#[test]
fn a_file_match_stop_inside_a_later_pass_after_a_rendered_hit_discards_the_pass() {
    let query = phrase_query();
    let corpus = Corpus::served(frontier(2..=15));
    let fixtures = &corpus.fixtures;
    // Two places: the first pass keeps `a/retry.rs` and r15 to r5; `a/retry.rs` is rendered and
    // added and the rejections committed before the second pass selects after r5.
    let options = options(
        ResultType::FileMatch,
        2,
        SearchOptions::default().max_file_bytes,
    );
    let order = candidates();
    let pass = pass_units(&corpus, &query);
    let begun = selected_units(&corpus, &query)
        + matcher_units(&query)
        + added_units(&corpus, &query)
        + checks(fixtures, &query, &order[1..12]);
    let key = key_of(fixtures, &query, FILE_MATCH, "r/r5.rs");
    for units in begun..begun + pass {
        let page = corpus.search(&query, options, units, None).unwrap();
        assert!(stopped(&page), "{units} units");
        assert!(page.execution.artifacts_examined > 2, "{units} units");
        assert_eq!(
            file_match_page(&page),
            (vec!["a/retry.rs".to_owned()], key.clone()),
            "{units} units: inside the second pass"
        );
    }
}

#[test]
fn a_stop_inside_the_preparation_of_the_term_matchers_makes_no_progress() {
    let query = phrase_query();
    let corpus = Corpus::served(frontier(2..=15));
    let options = options(
        ResultType::FileMatch,
        1,
        SearchOptions::default().max_file_bytes,
    );
    // The work before the first pass: the module ranking, the statistics and what precedes
    // them, then the matchers of the file-match search.
    let before = selected_units(&corpus, &query) - pass_units(&corpus, &query);
    let matchers = matcher_units(&query);
    assert!(matchers > 0);
    for units in before..before + matchers {
        match corpus.search(&query, options, units, None) {
            Err(SearchError::NoProgress(stop)) => {
                assert_eq!(stop.reason, PartialReason::WorkLimit, "{units} units");
                assert_eq!(stop.execution.work_units, before, "{units} units");
                assert_eq!(stop.execution.artifacts_examined, 0, "{units} units");
            }
            other => panic!("{units} units: {other:?}"),
        }
    }
    // With the matchers prepared, the first pass starts.
    match corpus.search(&query, options, before + matchers, None) {
        Err(SearchError::NoProgress(stop)) => assert_eq!(stop.execution.artifacts_examined, 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_stop_while_a_hit_is_rendered_after_rejections_ends_at_the_last_rejection() {
    // Repository 1 in two partitions: the rejections r5 to r2 of [`frontier`], which rank
    // before `z/last.rs`, the only hit.
    let mut parts = vec![vec![], vec![]];
    for k in 2..=5 {
        let content = format!("retry budge\nbudget{}\n", " retry".repeat(k));
        parts[k % 2].push(file(&format!("r/r{k}.rs"), &content));
    }
    parts[1].push(file("z/last.rs", "retry budget\n"));
    let corpus = Corpus::served(repository(1, parts));
    let fixtures = &corpus.fixtures;
    let query = phrase_query();
    assert!(
        !QueryPlan::from_prepared(query.clone())
            .unwrap()
            .exact_sets()
    );
    let order: Vec<String> = ["r/r5.rs", "r/r4.rs", "r/r3.rs", "r/r2.rs", "z/last.rs"]
        .map(String::from)
        .into();
    let keys: Vec<Vec<u8>> = order
        .iter()
        .map(|p| key_of(fixtures, &query, FILE_MATCH, p))
        .collect();
    assert!(keys.is_sorted(), "candidates in this order");
    let max = SearchOptions::default().max_file_bytes;
    // One place: one pass keeps every candidate; the file-name search's work through it is its
    // whole work less its checks and its row.
    let names = corpus
        .search(
            &query,
            options(ResultType::FileName, 1, max),
            UNBOUNDED,
            None,
        )
        .unwrap();
    assert_eq!(names.execution.artifacts_examined, 2, "one pass");
    let selected =
        names.execution.work_units - checks(fixtures, &query, &order) - row_units("z/last.rs");
    let options = options(ResultType::FileMatch, 1, max);
    let full = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    let hit = file_hits(&full)[0];
    assert_eq!(hit.file.path.as_str(), "z/last.rs");
    // The rendering of `z/last.rs`: what the file-match search spends on it beyond a file-name
    // hit, less its capture and the content-match bytes of its row.
    let capture = capture_units(fixtures, &query, "z/last.rs");
    let render = rendered_units(&corpus, &query, "z/last.rs")
        - capture
        - (row_bytes(hit) as u64 - row_units("z/last.rs"));
    assert!(render > 0);
    // When the rendering starts: the pass, the matchers, the rejections committed, the hit
    // checked and captured.
    let start = selected + matcher_units(&query) + checks(fixtures, &query, &order) + capture;
    for units in start..start + render {
        let page = corpus.search(&query, options, units, None).unwrap();
        assert!(stopped(&page), "{units} units");
        assert!(page.results.is_empty(), "{units} units");
        assert_eq!(
            order::ranked(FILE_MATCH, &next_rank(&page).unwrap()),
            keys[3],
            "{units} units: inside the rendering, after the last rejection r2"
        );
    }
}

#[test]
fn a_search_reads_the_pinned_build_of_two_loaded_builds() {
    let older = |partition, files| fixture(identity(1, 1), partition, 2, files);
    let newer = |files| fixture(identity(1, 2), 0, 1, files);
    let fixtures = [
        older(
            0,
            vec![
                file("src/retry.rs", "retry retry budget\n"),
                file("src/budget.rs", "budget\n"),
            ],
        ),
        older(1, vec![file("docs/retry.md", "retry\n")]),
        newer(vec![
            file("src/retry.rs", "retry budget budget\n"),
            file("lib/retry.rs", "retry\n"),
            file("lib/cache.rs", "cache\n"),
            file("lib/budget.rs", "budget budget budget\n"),
        ]),
    ];
    let query = prepare(text("retry budget"));
    let options = options(
        ResultType::FileMatch,
        2,
        SearchOptions::default().max_file_bytes,
    );
    let mut keys = vec![];
    for build in [1, 2] {
        let mut corpus = Corpus::served(fixtures.iter().map(copy).collect());
        assert_eq!(corpus.pins.len(), 2, "both builds are loaded");
        corpus
            .pins
            .retain(|b| *b == BuildPin::from(&identity(1, build)));
        let mut coverage = Coverage::default();
        follow(
            &corpus,
            &query,
            options,
            None,
            None,
            &format!("build {build}"),
            &mut coverage,
        );
        assert!(coverage.hits > 0);
        keys.push(
            search(&corpus.request(&query, options))
                .hits()
                .iter()
                .map(|h| h.key.clone())
                .collect::<Vec<_>>(),
        );
    }
    assert_ne!(keys[0], keys[1], "the builds rank differently");
}

/// Another fixture of the same shard: the same reference and reader.
fn copy(fixture: &Fixture) -> Fixture {
    Fixture {
        reference: fixture.reference.clone(),
        reader: fixture.reader.clone(),
    }
}

/// The response bytes of a file hit's row: its path, language, fixed fields and content match.
pub(crate) fn row_bytes(hit: &SearchHit) -> usize {
    hit.file.path.as_str().len()
        + hit.language.len()
        + corfedo_search::HIT_OVERHEAD_BYTES
        + hit.content_match.as_ref().map_or(0, |c| {
            c.ranges.len() * 24
                + 32
                + c.chunks
                    .iter()
                    .map(|ch| ch.content.len() + ch.highlights.len() * 24 + 64)
                    .sum::<usize>()
        })
}

/// The path prefix of the files of [`long_rows`].
const LONG: usize = 4080;
/// Two shards of 300 files whose rows take over 4,190 bytes: their path, language and fixed
/// fields, and their content match.
fn long_rows() -> Corpus {
    let long = "x".repeat(LONG);
    Corpus::served(repository(
        1,
        (0..2)
            .map(|p| {
                (0..300)
                    .map(|i| file(&format!("{long}/f{p}{i:03}.rs"), "retry\n"))
                    .collect()
            })
            .collect(),
    ))
}

#[test]
fn a_full_response_ends_the_page_at_its_last_hit() {
    let corpus = long_rows();
    let query = prepare(text("retry"));
    let options = options(
        ResultType::FileMatch,
        1000,
        SearchOptions::default().max_file_bytes,
    );
    let page = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    let hits = file_hits(&page);
    let row = row_bytes(hits[0]);
    assert!(row > LONG + "/f0000.rs".len() + "rust".len() + corfedo_search::HIT_OVERHEAD_BYTES);
    assert!(hits.iter().all(|h| row_bytes(h) == row));
    assert_eq!(page.results.len(), corfedo_search::MAX_RESPONSE_BYTES / row);
    assert!(
        page.execution
            .partial_reasons
            .contains(&PartialReason::OutputTruncated)
    );
    assert_eq!(
        page.next,
        page.results.last().map(|r| r.position(options.result_type))
    );
    let expected = search(&corpus.request(&query, options));
    let keys: Vec<Vec<u8>> = hits
        .iter()
        .map(|h| order::ranked(FILE_MATCH, &h.rank))
        .collect();
    let slice: Vec<Vec<u8>> = expected.hits()[..keys.len()]
        .iter()
        .map(|h| h.key.clone())
        .collect();
    assert_eq!(keys, slice);
    let mut coverage = Coverage::default();
    follow(
        &corpus,
        &query,
        options,
        None,
        None,
        "full responses",
        &mut coverage,
    );
    assert_eq!(coverage.hits, 600);
}

#[test]
fn the_unsearched_texts_take_their_bytes_of_a_full_response_before_the_rows() {
    let corpus = long_rows();
    // Four distinct texts of filler words, about 60 KiB with their framing.
    let texts: Vec<String> = (1..=4)
        .map(|k| {
            let mut t = "of ".repeat(k);
            while t.len() + "the ".len() <= 15_000 {
                t.push_str("the ");
            }
            t.trim_end().to_owned()
        })
        .collect();
    let query = prepare(SearchAst::And(
        std::iter::once(text("retry"))
            .chain(texts.iter().map(|t| text(t)))
            .collect(),
    ));
    let options = options(
        ResultType::FileMatch,
        1000,
        SearchOptions::default().max_file_bytes,
    );
    let page = corpus.search(&query, options, UNBOUNDED, None).unwrap();
    assert_eq!(page.unsearched_texts, texts);
    let listed: usize = texts
        .iter()
        .map(|t| t.len() + corfedo_search::UNSEARCHED_TEXT_OVERHEAD_BYTES)
        .sum();
    let hits = file_hits(&page);
    let row = row_bytes(hits[0]);
    assert!(hits.iter().all(|h| row_bytes(h) == row));
    let fit = (corfedo_search::MAX_RESPONSE_BYTES - listed) / row;
    assert_eq!(page.results.len(), fit);
    // Without the list more rows would fit.
    assert!(fit < corfedo_search::MAX_RESPONSE_BYTES / row);
    assert!(fit * row + listed <= corfedo_search::MAX_RESPONSE_BYTES);
    assert!(
        page.execution
            .partial_reasons
            .contains(&PartialReason::OutputTruncated)
    );
    assert_eq!(
        page.next,
        page.results.last().map(|r| r.position(options.result_type))
    );
}
