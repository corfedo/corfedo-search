//! Searches across nodes with a supplied module ranking against one node that ranks by itself.
//!
//! On seeded random corpora of several repositories with files in many modules, the pinned
//! builds are split over 2, 3 and 5 simulated nodes, each a search engine and a module index of
//! its own. Some nodes also hold builds the search does not pin: a newer build of a pinned
//! repository, chosen by its greater assignment revision, and repositories outside the pins whose
//! files and modules match the queries. For queries with a module text, the rounds run as a
//! gateway runs them: every node's statistics, their sum, every node's candidates scored with
//! it, the cut of all candidates, and a search on every node with its own modules of the cut and
//! their ranks in the whole cut. The nodes' hits merge by order key, compared as unsigned bytes,
//! and the merged pages, followed from the start with small page sizes, equal hit for hit the
//! pages of one node holding every build, which ranks the pinned builds itself, at the same
//! positions; the cut equals that node's module ranking, modules and score bits; and the pages
//! return every hit of that node's order once.
//!
//! A supplied ranking is checked: at most [`MODULE_DEPTH`] modules, ranks below it and strictly
//! ascending, no module twice, every module of a pinned repository. An empty one gives no file a
//! module rank. A search with a supplied ranking spends no work on ranking and reads no module
//! index. A supplied ranking applies also to a query without a module text, for which the node
//! ranks no module itself; repository results do not depend on it.
use crate::common::{Seed, budget, fixture_with_modules, install, scope, tenant};
use crate::files::{UNBOUNDED, file_hits, module, next_rank, options};
use crate::support::*;
use corfedo_discovery::{
    ModuleQuery, ModuleRanking, RankedModule, Segment, cut_modules, index::DiscoverySnapshot,
};
use corfedo_model::{
    AssignmentRevision, BuildPin, ExecutionBudget, RepositoryId, WorkCancellation, WorkMeter,
};
use corfedo_module_extract::ModuleMetadata;
use corfedo_search::{
    Cancellation, MODULE_DEPTH, ModuleRank, ModuleSource, QueryInput, RankKey, SearchEngine,
    SearchError, SearchHit, SearchPage, SearchPosition, SearchRequest, order,
};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Words of file contents, module identifiers and concepts, repository names and queries.
const WORDS: &[&str] = &[
    "retry", "budget", "token", "cache", "parser", "handler", "policy", "config",
];
const SEPARATORS: &[&str] = &[" ", "_", "\n", ".", "(", "::"];
const TOPS: &[&str] = &["src", "lib", "pkg"];
const OWNERS: &[&str] = &["acme", "retry", "beta"];
const CATEGORIES: &[&str] = &["source", "source", "source", "tests"];

/// The shards of one build; its partition 0 holds the build's module index.
struct Build {
    pin: BuildPin,
    shards: Vec<Fixture>,
}

impl Build {
    fn copies(&self) -> impl Iterator<Item = Fixture> + '_ {
        self.shards.iter().map(|f| Fixture {
            reference: f.reference.clone(),
            reader: f.reader.clone(),
        })
    }
}

/// A random build `build` of repository `id`: up to 40 files in up to 32 directories over up
/// to three partitions, and modules with one to three words for about three quarters of the
/// directories.
fn build(seed: &mut Seed, id: u64, build: u128) -> Build {
    let directories: Vec<String> = (0..8 + seed.next(24))
        .map(|k| format!("{}/{}{k}", seed.pick(TOPS), seed.pick(WORDS)))
        .collect();
    let partitions = 1 + seed.next(3);
    let mut files = vec![vec![]; partitions];
    for i in 0..6 + seed.next(34) {
        let content: String = (0..2 + seed.next(10))
            .map(|_| format!("{}{}", seed.pick(WORDS), seed.pick(SEPARATORS)))
            .collect();
        let directory = &directories[seed.next(directories.len())];
        let path = format!("{directory}/{}{i}.rs", seed.pick(WORDS));
        files[seed.next(partitions)].push(file(&path, &content));
    }
    let repository = repo(id);
    let mut modules: Vec<ModuleMetadata> = vec![];
    for directory in &directories {
        if seed.next(4) == 0 {
            continue;
        }
        let words = (0..1 + seed.next(3)).map(|_| seed.pick(WORDS)).collect();
        let mut m = module(repository, directory, words);
        for (_, count) in &mut m.identifiers {
            *count = 1 + seed.next(5) as u32;
        }
        m.quality_millis = seed.next(1001) as u32;
        m.category = seed.pick(CATEGORIES).into();
        modules.push(m);
    }
    let name = format!("{}/{}", seed.pick(OWNERS), seed.pick(WORDS));
    let section = corfedo_module_extract::encode_module_index(&name, &modules).unwrap();
    let content = identity(id, build);
    let count = partitions as u32;
    let shards = (files.into_iter().enumerate())
        .map(|(p, files)| {
            let artifact = uuid::Uuid::new_v4().to_string().parse().unwrap();
            let modules = if p == 0 { section.clone() } else { vec![] };
            fixture_with_modules(content.clone(), p as u32, count, files, artifact, modules)
        })
        .collect();
    Build {
        pin: BuildPin::from(&content),
        shards,
    }
}

/// A corpus: the pinned builds, newer builds of some pinned repositories and builds of
/// repositories outside the pins.
struct Corpus {
    pinned: Vec<Build>,
    newer: Vec<Build>,
    unrelated: Vec<Build>,
}

fn corpus(seed: &mut Seed) -> Corpus {
    let pinned: Vec<Build> = (1..=5 + seed.next(8) as u64)
        .map(|id| build(seed, id, u128::from(id) * 10))
        .collect();
    let mut newer = vec![];
    for id in pinned.iter().map(|b| b.pin.repository_id.get()) {
        if seed.next(2) == 0 {
            newer.push(build(seed, id, u128::from(id) * 10 + 1));
        }
    }
    let unrelated = (101..=101 + seed.next(3) as u64)
        .map(|id| build(seed, id, u128::from(id) * 10))
        .collect();
    Corpus {
        pinned,
        newer,
        unrelated,
    }
}

/// A search node: the builds it holds, served and in its module index, and the pins and scope
/// of its requests.
pub(crate) struct Node {
    pub(crate) engine: SearchEngine,
    pub(crate) modules: DiscoverySnapshot,
    scope: Vec<u64>,
    pub(crate) pins: Vec<BuildPin>,
}

impl Node {
    /// A node holding `builds`, the pinned and unrelated ones at assignment revision 1 and the
    /// newer ones at 2, whose requests pin `pins` within `scope`.
    fn new(builds: &[(&Build, u64)], pins: Vec<BuildPin>, scope: Vec<u64>) -> Self {
        let engine = SearchEngine::new();
        let fixtures: Vec<Fixture> = builds.iter().flat_map(|(b, _)| b.copies()).collect();
        install(&engine, &fixtures, 1);
        let segments = (builds.iter())
            .map(|(b, revision)| {
                let segment = Segment::build(b.shards[0].reader.clone(), |_| Ok(None)).unwrap();
                (AssignmentRevision::new(*revision).unwrap(), segment)
            })
            .collect();
        let modules = DiscoverySnapshot::new(tenant())
            .update(&[], &[], segments)
            .unwrap();
        Self {
            engine,
            modules,
            scope,
            pins,
        }
    }

    pub(crate) fn request(
        &self,
        query: &PreparedQuery,
        options: SearchOptions,
        after: Option<SearchPosition>,
    ) -> SearchRequest {
        let mut request = SearchRequest::new(scope(&self.scope), SearchAst::MatchAll);
        request.query = QueryInput::Prepared(query.clone());
        request.options = options;
        request.budget = budget(UNBOUNDED);
        request.builds = self.pins.clone();
        request.after = after;
        request
    }

    pub(crate) fn search(
        &self,
        source: ModuleSource<'_>,
        query: &PreparedQuery,
        options: SearchOptions,
        after: Option<SearchPosition>,
    ) -> Result<SearchPage, SearchError> {
        self.engine.search_with_modules(
            Some(source),
            self.request(query, options, after),
            Cancellation::default(),
            deadline(),
            None,
        )
    }

    /// This node's modules of `cut` with their ranks in it.
    fn own(&self, cut: &[RankedModule]) -> Vec<ModuleRank> {
        (cut.iter().enumerate())
            .filter(|(_, m)| {
                self.pins
                    .iter()
                    .any(|p| p.repository_id == m.key.repository_id)
            })
            .map(|(rank, m)| ModuleRank {
                key: m.key.clone(),
                rank: rank as u32,
            })
            .collect()
    }
}

pub(crate) fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

pub(crate) fn meter() -> WorkMeter {
    WorkMeter::new(
        ExecutionBudget {
            deadline_ms: 60_000,
            max_work_units: UNBOUNDED,
        },
        WorkCancellation::default(),
    )
    .unwrap()
}

/// The cut of `query` across `nodes`: the statistics of every node, their sum, the candidates of
/// every node scored with it, and the first [`MODULE_DEPTH`] of them.
fn rounds(nodes: &[Node], query: &PreparedQuery) -> Vec<RankedModule> {
    let request = |node: &Node| node.request(query, SearchOptions::default(), None);
    let module_query = ModuleQuery::new(query.module_text(), query.trait_preference().tests);
    let mut sum = corfedo_discovery::ModuleStatistics::empty(&module_query);
    for node in nodes {
        let (part, _) = (node.engine)
            .module_statistics(
                &node.modules,
                &request(node),
                &module_query,
                Cancellation::default(),
                deadline(),
            )
            .unwrap();
        sum.add(&part).unwrap();
    }
    let mut candidates = vec![];
    for node in nodes {
        let (mine, _) = (node.engine)
            .module_candidates(
                &node.modules,
                &request(node),
                &module_query,
                &sum,
                Cancellation::default(),
                deadline(),
            )
            .unwrap();
        candidates.extend(mine);
    }
    cut_modules(candidates)
}

/// The modules of a ranking with the bits of their scores.
pub(crate) fn exact(ranking: &[RankedModule]) -> Vec<(ModuleKey, u32)> {
    (ranking.iter())
        .map(|m| (m.key.clone(), m.score.to_bits()))
        .collect()
}

/// The page of `node` searched with `source` after `after`, its hits and `next`.
fn page(
    node: &Node,
    source: ModuleSource<'_>,
    query: &PreparedQuery,
    options: SearchOptions,
    after: Option<&RankKey>,
) -> (Vec<SearchHit>, Option<RankKey>) {
    let at = after.map(|a| crate::files::file_position(options.result_type, a.clone()));
    let page = node.search(source, query, options, at).unwrap();
    let hits = file_hits(&page).into_iter().cloned().collect();
    (hits, next_rank(&page))
}

/// What the comparisons covered.
#[derive(Default, Debug)]
struct Coverage {
    /// Queries with a module text, those with a module ranking and those whose ranking fills
    /// the cut.
    queries: usize,
    ranked: usize,
    full: usize,
    /// Comparisons whose cut holds modules of more than one node, and those in which a node gets
    /// a module whose rank in the cut is not its place in the node's list.
    spanning: usize,
    interleaved: usize,
    /// Merged pages, their hits and those with a module rank.
    pages: usize,
    hits: usize,
    module_ranked: usize,
}

/// The hits of `reference`'s pages of `query`, followed from the start with its own `next`.
fn reference_order(
    reference: &Node,
    query: &PreparedQuery,
    options: SearchOptions,
) -> Vec<SearchHit> {
    let mut order = vec![];
    let mut at: Option<RankKey> = None;
    loop {
        let source = ModuleSource::Index(&reference.modules);
        let (hits, next) = page(reference, source, query, options, at.as_ref());
        order.extend(hits);
        let Some(next) = next else { break order };
        at = Some(next);
    }
}

/// Follows the merged pages of `query` across `nodes`, each searched with its list of `lists`,
/// from the start and compares each with the page of `reference` at the same position; the
/// merged pages' hits.
fn follow(
    nodes: &[Node],
    lists: &[Vec<ModuleRank>],
    reference: &Node,
    query: &PreparedQuery,
    options: SearchOptions,
    case: &str,
    coverage: &mut Coverage,
) -> Vec<SearchHit> {
    let projection = match options.result_type {
        ResultType::FileMatch => FILE_MATCH,
        _ => FILE_NAME,
    };
    let key = |hit: &SearchHit| order::ranked(projection, &hit.rank);
    let mut after: Option<RankKey> = None;
    let mut merged: Vec<SearchHit> = vec![];
    loop {
        let mut hits = vec![];
        let mut more = false;
        for (node, list) in nodes.iter().zip(lists) {
            let source = ModuleSource::Ranked(list);
            let (mine, next) = page(node, source, query, options, after.as_ref());
            more |= next.is_some();
            hits.extend(mine);
        }
        hits.sort_by_key(key);
        more |= hits.len() > options.page_size;
        hits.truncate(options.page_size);
        let source = ModuleSource::Index(&reference.modules);
        let (want, _) = page(reference, source, query, options, after.as_ref());
        assert_eq!(hits, want, "{case}: the page after {after:?}");
        let keys: Vec<Vec<u8>> = hits.iter().map(key).collect();
        let wanted: Vec<Vec<u8>> = want.iter().map(key).collect();
        assert_eq!(keys, wanted, "{case}: the keys after {after:?}");
        coverage.pages += 1;
        coverage.hits += hits.len();
        coverage.module_ranked += (hits.iter())
            .filter(|h| h.rank.module_rank < MODULE_DEPTH as u32)
            .count();
        let Some(last) = hits.last().filter(|_| more) else {
            merged.extend(hits);
            break;
        };
        after = Some(last.rank.clone());
        merged.extend(hits);
    }
    merged
}

/// A random text of two or three words, or two such texts in an `or`.
fn random_query(seed: &mut Seed) -> SearchAst {
    fn words(seed: &mut Seed) -> SearchAst {
        let count = 2 + seed.next(2);
        text(
            &(0..count)
                .map(|_| seed.pick(WORDS))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
    match seed.next(4) {
        0 => or(vec![words(seed), words(seed)]),
        _ => words(seed),
    }
}

#[test]
fn rounds_across_nodes_give_the_pages_of_one_node() {
    let mut coverage = Coverage::default();
    for s in 1..=4u64 {
        let mut seed = Seed(0x7a0c_0000 + s);
        let corpus = corpus(&mut seed);
        let pins: Vec<BuildPin> = corpus.pinned.iter().map(|b| b.pin).collect();
        let pinned_ids: Vec<u64> = pins.iter().map(|p| p.repository_id.get()).collect();
        // The reference holds every build; its scope also holds the unrelated repositories.
        let mut everything: Vec<(&Build, u64)> = corpus.pinned.iter().map(|b| (b, 1)).collect();
        everything.extend(corpus.newer.iter().map(|b| (b, 2)));
        everything.extend(corpus.unrelated.iter().map(|b| (b, 1)));
        let mut wide_scope = pinned_ids.clone();
        wide_scope.extend(corpus.unrelated.iter().map(|b| b.pin.repository_id.get()));
        let reference = Node::new(&everything, pins.clone(), wide_scope);
        let splits: Vec<Vec<Node>> = [2, 3, 5]
            .into_iter()
            .map(|n| {
                // Pinned builds go round the nodes first so that each node pins one.
                let mut owners: Vec<usize> = (0..pins.len())
                    .map(|i| if i < n { i } else { seed.next(n) })
                    .collect();
                owners.rotate_left(seed.next(pins.len()));
                (0..n)
                    .map(|k| {
                        let mine: Vec<&Build> = (corpus.pinned.iter())
                            .zip(&owners)
                            .filter(|(_, o)| **o == k)
                            .map(|(b, _)| b)
                            .collect();
                        let mut builds: Vec<(&Build, u64)> = mine.iter().map(|b| (*b, 1)).collect();
                        for b in &corpus.newer {
                            let own =
                                (mine.iter()).any(|m| m.pin.repository_id == b.pin.repository_id);
                            if own || seed.next(3) == 0 {
                                builds.push((b, 2));
                            }
                        }
                        for b in &corpus.unrelated {
                            if seed.next(2) == 0 {
                                builds.push((b, 1));
                            }
                        }
                        let pins: Vec<BuildPin> = mine.iter().map(|b| b.pin).collect();
                        let ids = pins.iter().map(|p| p.repository_id.get()).collect();
                        Node::new(&builds, pins, ids)
                    })
                    .collect()
            })
            .collect();
        for q in 0..10 {
            let ast = random_query(&mut seed);
            let query = prepare(ast.clone());
            if query.module_text().is_empty() {
                continue;
            }
            coverage.queries += 1;
            let module_query =
                ModuleQuery::new(query.module_text(), query.trait_preference().tests);
            let pinned = reference.modules.pinned(tenant(), &pins).unwrap();
            let want = match pinned.rank(&module_query, &mut meter()) {
                ModuleRanking::Ranked(ranked) => ranked,
                ModuleRanking::Stopped => panic!("an unbounded ranking"),
            };
            coverage.ranked += usize::from(!want.is_empty());
            coverage.full += usize::from(want.len() == MODULE_DEPTH);
            let result_type = [ResultType::FileMatch, ResultType::FileName][q % 2];
            let page_size = [3, 4, 6][seed.next(3)];
            let options = options(
                result_type,
                page_size,
                SearchOptions::default().max_file_bytes,
            );
            let order = reference_order(&reference, &query, options);
            for nodes in &splits {
                let case = format!("seed {s} query {q} {ast:?}, {} nodes", nodes.len());
                let cut = rounds(nodes, &query);
                assert_eq!(exact(&cut), exact(&want), "{case}: the module ranking");
                let lists: Vec<Vec<ModuleRank>> = nodes.iter().map(|n| n.own(&cut)).collect();
                coverage.spanning +=
                    usize::from(lists.iter().filter(|l| !l.is_empty()).count() > 1);
                coverage.interleaved += usize::from(
                    lists
                        .iter()
                        .any(|l| (l.iter().enumerate()).any(|(i, m)| m.rank as usize != i)),
                );
                let merged = follow(
                    nodes,
                    &lists,
                    &reference,
                    &query,
                    options,
                    &case,
                    &mut coverage,
                );
                assert_eq!(merged, order, "{case}: the merged pages");
                let files: BTreeSet<(RepositoryId, &str)> = (merged.iter())
                    .map(|h| (h.file.build.repository_id, h.file.path.as_str()))
                    .collect();
                assert_eq!(files.len(), merged.len(), "{case}: every file once");
            }
        }
    }
    // Many cuts are full, and the cuts span nodes with ranks that are not the places in a
    // node's list.
    assert!(
        coverage.queries >= 35
            && coverage.ranked >= 30
            && coverage.full >= 10
            && coverage.spanning >= 100
            && coverage.interleaved >= 100
            && coverage.pages >= 3000
            && coverage.hits >= 10_000
            && coverage.module_ranked >= 5000,
        "{coverage:?}"
    );
}

/// A small corpus of three pinned repositories with modules, served by one node whose module
/// index holds every build, and a query with a module text.
pub(crate) fn small() -> (Node, PreparedQuery) {
    let mut seed = Seed(0x5a11);
    let builds: Vec<Build> = (1..=3)
        .map(|id| build(&mut seed, id, u128::from(id)))
        .collect();
    let held: Vec<(&Build, u64)> = builds.iter().map(|b| (b, 1)).collect();
    let pins = builds.iter().map(|b| b.pin).collect();
    // Repository 4 is in the scope and not pinned.
    let node = Node::new(&held, pins, vec![1, 2, 3, 4]);
    let query = prepare(text("retry budget cache"));
    assert!(!query.module_text().is_empty());
    (node, query)
}

fn rank(id: u64, directory: &str, rank: u32) -> ModuleRank {
    ModuleRank {
        key: crate::support::module(id, directory),
        rank,
    }
}

fn file_options(page_size: usize) -> SearchOptions {
    options(
        ResultType::FileMatch,
        page_size,
        SearchOptions::default().max_file_bytes,
    )
}

#[test]
fn a_supplied_ranking_that_breaks_a_rule_is_invalid() {
    let (node, query) = small();
    let too_many: Vec<ModuleRank> = (0..=MODULE_DEPTH as u32)
        .map(|r| rank(1, &format!("m{r}"), r))
        .collect();
    let cases: Vec<(Vec<ModuleRank>, &str)> = vec![
        (too_many, "module ranking size"),
        (vec![rank(1, "a", 3), rank(2, "a", 100)], "module rank"),
        (vec![rank(1, "a", 3), rank(2, "a", 3)], "module rank order"),
        (vec![rank(1, "a", 7), rank(2, "a", 2)], "module rank order"),
        (
            vec![rank(1, "a", 0), rank(1, "a", 4)],
            "duplicate ranked module",
        ),
        // Repository 4 is in the scope and not pinned; repository 9 is in neither.
        (
            vec![rank(1, "a", 0), rank(4, "a", 1)],
            "ranked module repository",
        ),
        (vec![rank(9, "a", 5)], "ranked module repository"),
    ];
    for (list, reason) in cases {
        for result_type in [
            ResultType::FileMatch,
            ResultType::FileName,
            ResultType::Repository,
        ] {
            let options = options(result_type, 5, SearchOptions::default().max_file_bytes);
            match node.search(ModuleSource::Ranked(&list), &query, options, None) {
                Err(SearchError::Invalid(r)) => assert_eq!(r, reason, "{list:?}"),
                other => panic!("{reason}, {result_type:?}: {other:?}"),
            }
        }
    }
    // Gaps between ranks are valid, and so are ranks up to the last one.
    let list = [rank(1, "a", 0), rank(2, "a", 40), rank(3, "a", 99)];
    assert!((node.search(ModuleSource::Ranked(&list), &query, file_options(5), None)).is_ok());
    // With pins that are not valid, a ranked module of a repository they do not pin is found
    // first; a ranking of pinned repositories leaves the pins' error.
    let (mut repeated, _) = small();
    repeated.pins.push(repeated.pins[0]);
    for (list, reason) in [
        (
            vec![rank(1, "a", 0), rank(4, "a", 1)],
            "ranked module repository",
        ),
        (list.to_vec(), "duplicate build repository"),
        (vec![], "duplicate build repository"),
    ] {
        match repeated.search(ModuleSource::Ranked(&list), &query, file_options(5), None) {
            Err(SearchError::Invalid(r)) => assert_eq!(r, reason, "{list:?}"),
            other => panic!("{reason}: {other:?}"),
        }
    }
}

#[test]
fn an_empty_supplied_ranking_gives_no_file_a_module_rank() {
    let (node, query) = small();
    let ranked = node
        .search(
            ModuleSource::Index(&node.modules),
            &query,
            file_options(200),
            None,
        )
        .unwrap();
    assert!(
        (file_hits(&ranked).iter()).any(|h| h.rank.module_rank < MODULE_DEPTH as u32),
        "the node's own ranking ranks a hit's module"
    );
    let page = node
        .search(ModuleSource::Ranked(&[]), &query, file_options(200), None)
        .unwrap();
    assert!(!page.results.is_empty());
    assert!(
        (file_hits(&page).iter()).all(|h| h.rank.module_rank == MODULE_DEPTH as u32),
        "{page:?}"
    );
    let unranked = node
        .engine
        .search_with_modules(
            None,
            node.request(&query, file_options(200), None),
            Cancellation::default(),
            deadline(),
            None,
        )
        .unwrap();
    assert_eq!(page.results, unranked.results);
    assert_eq!(page.execution.work_units, unranked.execution.work_units);
}

#[test]
fn a_supplied_ranking_spends_no_ranking_work_and_reads_no_module_index() {
    let (node, query) = small();
    let pins = node.pins.clone();
    let own = node
        .search(
            ModuleSource::Index(&node.modules),
            &query,
            file_options(200),
            None,
        )
        .unwrap();
    let ranking = match (node.modules.pinned(tenant(), &pins).unwrap()).rank(
        &ModuleQuery::new(query.module_text(), query.trait_preference().tests),
        &mut meter(),
    ) {
        ModuleRanking::Ranked(ranked) => ranked,
        ModuleRanking::Stopped => panic!("an unbounded ranking"),
    };
    let list: Vec<ModuleRank> = (ranking.iter().enumerate())
        .map(|(r, m)| ModuleRank {
            key: m.key.clone(),
            rank: r as u32,
        })
        .collect();
    assert!(!list.is_empty());
    // The same corpus on a node whose module index holds none of the pinned builds.
    let mut seed = Seed(0x5a11);
    let builds: Vec<Build> = (1..=3)
        .map(|id| build(&mut seed, id, u128::from(id)))
        .collect();
    let other = build(&mut seed, 7, 7);
    let held: Vec<(&Build, u64)> = builds.iter().map(|b| (b, 1)).collect();
    let mut bare = Node::new(&held, pins.clone(), vec![1, 2, 3, 4]);
    bare.modules = Node::new(&[(&other, 1)], vec![other.pin], vec![7]).modules;
    assert!(matches!(
        bare.search(
            ModuleSource::Index(&bare.modules),
            &query,
            file_options(200),
            None
        ),
        Err(SearchError::MissingBuilds)
    ));
    let supplied = bare
        .search(ModuleSource::Ranked(&list), &query, file_options(200), None)
        .unwrap();
    assert_eq!(
        supplied.results, own.results,
        "the supplied ranking is the node's own"
    );
    // Without a ranking the same files are checked and rendered; with one the order alone
    // changes, at no further work.
    let unranked = bare
        .search(ModuleSource::Ranked(&[]), &query, file_options(200), None)
        .unwrap();
    assert_eq!(supplied.results.len(), unranked.results.len());
    assert!(supplied.next.is_none() && unranked.next.is_none());
    assert_eq!(supplied.execution.work_units, unranked.execution.work_units);
    assert!(
        own.execution.work_units > supplied.execution.work_units,
        "ranking spends work"
    );
}

#[test]
fn a_supplied_ranking_applies_to_a_query_without_a_module_text() {
    let (node, _) = small();
    // A match-all query and a query of one word have no module text, so the node ranks no
    // module of theirs.
    for ast in [SearchAst::MatchAll, text("retry")] {
        let query = prepare(ast.clone());
        assert!(query.module_text().is_empty(), "{ast:?}");
        let own = node
            .search(
                ModuleSource::Index(&node.modules),
                &query,
                file_options(200),
                None,
            )
            .unwrap();
        assert!(own.next.is_none(), "{ast:?}");
        let hits = file_hits(&own);
        assert!(
            (hits.iter()).all(|h| h.rank.module_rank == MODULE_DEPTH as u32),
            "{ast:?}"
        );
        // The supplied rank of the last hit's module is the module rank of its files.
        let last = hits.last().unwrap();
        let (repository, directory) = (
            last.file.build.repository_id,
            last.file.path.as_str().rsplit_once('/').unwrap().0,
        );
        let list = [rank(repository.get(), directory, 7)];
        let page = node
            .search(ModuleSource::Ranked(&list), &query, file_options(200), None)
            .unwrap();
        let supplied = file_hits(&page);
        assert_eq!(supplied.len(), hits.len(), "{ast:?}");
        assert!(supplied.iter().any(|h| h.rank.module_rank == 7), "{ast:?}");
        for hit in supplied {
            let module = (
                hit.file.build.repository_id,
                hit.file.path.as_str().rsplit_once('/'),
            );
            let expected = match module {
                (r, Some((d, _))) if r == repository && d == directory => 7,
                _ => MODULE_DEPTH as u32,
            };
            assert_eq!(hit.rank.module_rank, expected, "{ast:?} {hit:?}");
        }
        // Repository results take the supplied ranking and are those without one.
        let repositories = options(
            ResultType::Repository,
            200,
            SearchOptions::default().max_file_bytes,
        );
        let unranked = node
            .search(
                ModuleSource::Index(&node.modules),
                &query,
                repositories,
                None,
            )
            .unwrap();
        let ranked = node
            .search(ModuleSource::Ranked(&list), &query, repositories, None)
            .unwrap();
        assert!(!ranked.results.is_empty(), "{ast:?}");
        assert_eq!(ranked.results, unranked.results, "{ast:?}");
        assert_eq!(ranked.next, unranked.next, "{ast:?}");
    }
}
