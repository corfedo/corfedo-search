//! The query corpus, its queries and requests, the step checks and the walks through `next`
//! that the tally tests share.

pub(crate) use crate::common::*;
use corfedo_model::*;
use corfedo_query::{FilterAst, SearchAst};
use corfedo_search::*;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) const REPOSITORIES: u64 = 5;
pub(crate) const SHARDS: u64 = 11;
/// The file policy of the corpus requests: each repository's `big/huge.rs` is larger.
pub(crate) const MAX_FILE_BYTES: usize = 4096;

/// Five repositories over eleven shards of 40 files: named, plain, test, generated, vendor and
/// binary files in six languages. Some candidates hold the needle's quadgrams without it, some
/// hold `skip` or `needful`, and each repository's first shard holds a file over
/// [`MAX_FILE_BYTES`] whose needle the file policy hides.
pub(crate) fn corpus() -> SearchEngine {
    let engine = SearchEngine::new();
    let mut seed = Seed(0x7a11_7a11);
    let mut fixtures = Vec::new();
    for repository in 1..=REPOSITORIES {
        let partitions = partitions(repository);
        for partition in 0..partitions {
            let mut files: Vec<_> = (0..40)
                .map(|i| {
                    let dir = [
                        "src", "src", "lib", "tests", "dist", "vendor", "img", "docs",
                    ][seed.next(8)];
                    let (extension, language) = match dir {
                        "img" => ("png", "binary"),
                        "dist" => ("js", "javascript"),
                        "docs" => ("md", "markdown"),
                        _ => [("rs", "rust"), ("go", "go"), ("py", "python")][seed.next(3)],
                    };
                    let name = if seed.next(6) == 0 {
                        "needle".to_owned()
                    } else {
                        format!("f{i:02}")
                    };
                    let body = match seed.next(6) {
                        0 => "needl eedle\n".to_owned(),
                        1 => format!("{}needle\n", "x".repeat(300 * seed.next(10))),
                        2 => "needle()\n".repeat(1 + seed.next(40)),
                        3 => "skip needle\n".to_owned(),
                        4 => "needful\n".to_owned(),
                        _ => "nothing here\n".to_owned(),
                    };
                    let mut f = file(
                        &format!("{dir}/p{partition}/d{i:02}/{name}.{extension}"),
                        &body,
                    );
                    f.language = language.into();
                    f
                })
                .collect();
            if partition == 0 {
                files.push(file(
                    "big/huge.rs",
                    &format!("{}needle\n", "x".repeat(10_000)),
                ));
            }
            fixtures.push(fixture(
                identity(repository, u128::from(repository)),
                partition,
                partitions,
                files,
            ));
        }
    }
    install(&engine, &fixtures, 1);
    engine
}

/// The shards of a corpus repository.
pub(crate) fn partitions(repository: u64) -> u32 {
    1 + (repository % 3) as u32
}

fn ids() -> Vec<u64> {
    (1..=REPOSITORIES).collect()
}

pub(crate) fn not(query: SearchAst) -> SearchAst {
    SearchAst::Not(Box::new(query))
}

pub(crate) fn language(label: &str) -> SearchAst {
    SearchAst::Filter(FilterAst::Language(label.into()))
}

pub(crate) fn text(words: &str) -> SearchAst {
    SearchAst::Text { text: words.into() }
}

pub(crate) fn path_contains(text: &str) -> SearchAst {
    SearchAst::Filter(FilterAst::PathContains(text.into()))
}

/// The queries the tally is checked with: literals, a regex, `Or`, `Not`, path and language
/// filters, and a path leaf that admits the file the policy hides from content leaves.
pub(crate) fn queries() -> Vec<SearchAst> {
    vec![
        literal_query("needle"),
        SearchAst::Or(vec![literal_query("needle"), literal_query("needful")]),
        SearchAst::And(vec![literal_query("needle"), not(literal_query("skip"))]),
        regex("need(le|ful)"),
        SearchAst::And(vec![literal_query("needle"), path_contains("src/")]),
        SearchAst::And(vec![literal_query("needle"), language("go")]),
        SearchAst::Or(vec![literal_query("needle"), path_contains("huge")]),
        SearchAst::And(vec![SearchAst::MatchAll, not(language("rust"))]),
    ]
}

pub(crate) const UNBOUNDED: u64 = 4 * 1024 * 1024 * 1024;

/// A tally of `query` over `repositories` at the engine's builds with an [`UNBOUNDED`] budget and
/// the default file policy.
pub(crate) fn unbounded_request(
    engine: &SearchEngine,
    repositories: &[u64],
    query: SearchAst,
) -> TallyRequest {
    let mut request = TallyRequest::new(scope(repositories), query);
    request.builds = builds(engine);
    request.budget = budget(UNBOUNDED);
    request
}

/// An unbounded tally of `query` over the corpus with its file policy.
pub(crate) fn tally_request(engine: &SearchEngine, query: SearchAst) -> TallyRequest {
    let mut request = unbounded_request(engine, &ids(), query);
    request.max_file_bytes = MAX_FILE_BYTES;
    request
}

/// The preparation units of `query`'s plan.
pub(crate) fn preparation(query: &SearchAst) -> u64 {
    corfedo_search::plan::QueryPlan::new(query.clone())
        .unwrap()
        .preparation_units()
}

pub(crate) fn search_request(
    engine: &SearchEngine,
    query: SearchAst,
    page_size: usize,
) -> SearchRequest {
    let mut request = SearchRequest::new(scope(&ids()), query);
    request.builds = builds(engine);
    request.options.max_file_bytes = MAX_FILE_BYTES;
    request.options.page_size = page_size;
    request.budget = budget(UNBOUNDED);
    request
}

pub(crate) fn tally(
    engine: &SearchEngine,
    request: &TallyRequest,
    workers: Option<&WorkerPool>,
) -> Result<TallyStep, SearchError> {
    engine.tally_with_workers(
        request.clone(),
        Cancellation::default(),
        Instant::now() + Duration::from_secs(60),
        workers,
    )
}

/// A pool on which every walk with more than one shard fans out.
pub(crate) fn pool(threads: usize) -> WorkerPool {
    counted_pool(threads, Arc::default())
}

/// A [`pool`] that counts the workers it grants in `granted`.
pub(crate) fn counted_pool(threads: usize, granted: Arc<AtomicUsize>) -> WorkerPool {
    fan_out_pool(
        threads,
        Box::new(move || {
            granted.fetch_add(1, Ordering::AcqRel);
            Some(Box::new(()) as Box<dyn Send>)
        }),
    )
}

/// A file a file-match search returned: its position and language label.
pub(crate) type Found = (FilePosition, String);

/// Every file a file-match search of `request` returns, paging through its results,
/// in position order.
pub(crate) fn search_files(engine: &SearchEngine, mut request: SearchRequest) -> (Vec<Found>, u64) {
    let mut found = vec![];
    let mut units = 0;
    loop {
        let page = engine
            .search(None, request.clone(), Cancellation::default())
            .unwrap();
        units += page.execution.work_units;
        found.extend(
            files(&page)
                .into_iter()
                .map(|h| (h.rank.identity.file, h.language.clone())),
        );
        let Some(next) = page.next else { break };
        request.after = Some(next);
    }
    found.sort();
    (found, units)
}

/// What a tally of a query must count and report: the files a search returns and the
/// files over the file policy whose content the query's evaluation needs.
pub(crate) struct Expected {
    pub(crate) files: Vec<Found>,
    pub(crate) skipped: Vec<FilePosition>,
}

/// Whether evaluating `query` needs the content of a file whose path and language it does not
/// rule out first, for the queries of this file: a content leaf without a path or language leaf.
fn reads_content(query: &SearchAst) -> bool {
    fn leaves(query: &SearchAst, content: &mut bool, metadata: &mut bool) {
        match query {
            SearchAst::And(children) | SearchAst::Or(children) => {
                for child in children {
                    leaves(child, content, metadata);
                }
            }
            SearchAst::Not(inner) => leaves(inner, content, metadata),
            SearchAst::Literal { field: None, .. } | SearchAst::Regex { field: None, .. } => {
                *content = true
            }
            SearchAst::Filter(_) => *metadata = true,
            _ => {}
        }
    }
    let (mut content, mut metadata) = (false, false);
    leaves(query, &mut content, &mut metadata);
    content && !metadata
}

/// The positions of the corpus files over [`MAX_FILE_BYTES`].
fn oversized(engine: &SearchEngine) -> Vec<FilePosition> {
    let snapshot = engine.registry().snapshot(tenant());
    let mut positions = vec![];
    for shard in snapshot.active().flat_map(|(_, shards)| shards.iter()) {
        let content = shard.reference().content();
        let partition = shard.reference().partition().unwrap().ordinal();
        for ordinal in 0..shard.reader.file_count() {
            if shard.reader.file(ordinal).content_len() as usize > MAX_FILE_BYTES {
                positions.push(FilePosition {
                    repository_id: content.repository_id,
                    partition,
                    file_ordinal: ordinal,
                });
            }
        }
    }
    positions.sort();
    positions
}

pub(crate) fn expected(engine: &SearchEngine, query: &SearchAst) -> Expected {
    let (files, _) = search_files(engine, search_request(engine, query.clone(), 1000));
    Expected {
        files,
        skipped: if reads_content(query) {
            oversized(engine)
        } else {
            vec![]
        },
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) files: u64,
    pub(crate) repositories: BTreeMap<RepositoryId, u64>,
    pub(crate) languages: BTreeMap<String, u64>,
}

impl Counts {
    pub(crate) fn of(step: &TallyStep) -> Self {
        Self {
            files: step.files,
            repositories: step.repositories.clone(),
            languages: step.languages.clone(),
        }
    }

    pub(crate) fn add(&mut self, step: &TallyStep) {
        self.files += step.files;
        for (repository, n) in &step.repositories {
            *self.repositories.entry(*repository).or_default() += n;
        }
        for (label, n) in &step.languages {
            *self.languages.entry(label.clone()).or_default() += n;
        }
    }
}

/// The counts of the files of `all` after `after` up to and including `next`.
pub(crate) fn window(
    all: &[Found],
    after: Option<FilePosition>,
    next: Option<FilePosition>,
) -> Counts {
    let mut counts = Counts::default();
    for (position, language) in all {
        if after.is_some_and(|a| *position <= a) || next.is_some_and(|n| *position > n) {
            continue;
        }
        counts.files += 1;
        *counts
            .repositories
            .entry(position.repository_id)
            .or_default() += 1;
        *counts.languages.entry(language.clone()).or_default() += 1;
    }
    counts
}

pub(crate) fn position(repository: u64, partition: u32, file_ordinal: u32) -> FilePosition {
    FilePosition {
        repository_id: repo(repository),
        partition,
        file_ordinal,
    }
}

/// Checks a step of `request` against `all`: it counts exactly the files after `after` up to
/// and including `next`, it reports a file-policy skip exactly when a skipped file lies there,
/// `next` lies after `after`, a step with `next` names its stop and every step stays within its
/// budget.
pub(crate) fn check_step(request: &TallyRequest, step: &TallyStep, all: &Expected) {
    assert_eq!(
        Counts::of(step),
        window(&all.files, request.after, step.next),
        "after {:?} to {:?}",
        request.after,
        step.next
    );
    assert!(step.repositories.values().all(|n| *n > 0));
    assert!(step.languages.values().all(|n| *n > 0));
    assert!(step.execution.work_units <= request.budget.max_work_units);
    let stops: Vec<_> = step
        .execution
        .partial_reasons
        .iter()
        .filter(|r| **r != PartialReason::FilePolicySkip)
        .collect();
    let skipped = all
        .skipped
        .iter()
        .any(|p| request.after.is_none_or(|a| *p > a) && step.next.is_none_or(|n| *p <= n));
    assert_eq!(
        step.execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip),
        skipped,
        "skip after {:?} to {:?}: {:?}",
        request.after,
        step.next,
        step.execution.partial_reasons
    );
    match step.next {
        Some(next) => {
            assert!(request.after.is_none_or(|a| next > a));
            assert!(!stops.is_empty(), "a step with next stopped");
        }
        None => assert!(stops.is_empty(), "{stops:?}"),
    }
}

#[derive(Default)]
pub(crate) struct Walk {
    pub(crate) counts: Counts,
    pub(crate) steps: usize,
    /// Steps whose `next` lies inside a shard.
    pub(crate) inside: usize,
    pub(crate) units: u64,
}

/// Follows `next` from `request`'s position, checking every step against `all`: the counts of
/// the steps when they reach the end, `None` when a step cannot progress.
pub(crate) fn follow(
    engine: &SearchEngine,
    mut request: TallyRequest,
    workers: Option<&WorkerPool>,
    all: &Expected,
) -> Option<Walk> {
    let mut walk = Walk::default();
    for _ in 0..100_000 {
        match tally(engine, &request, workers) {
            Ok(step) => {
                check_step(&request, &step, all);
                walk.counts.add(&step);
                walk.steps += 1;
                walk.units += step.execution.work_units;
                let Some(next) = step.next else {
                    return Some(walk);
                };
                walk.inside += usize::from(next.file_ordinal != u32::MAX);
                request.after = Some(next);
            }
            Err(SearchError::NoProgress(stop)) => {
                assert!(stop.execution.work_units <= request.budget.max_work_units);
                assert_ne!(stop.reason, PartialReason::Cancelled);
                return None;
            }
            Err(e) => panic!("{e:?}"),
        }
    }
    panic!("no end")
}
