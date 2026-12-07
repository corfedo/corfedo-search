//! Search. The query is prepared and planned and the superindex admits shards.
//!
//! File and file-name results: the module ranking of the pinned builds runs once when the query
//! has a module text, unless the request brings a ranking across nodes, and the term factors of
//! each repository are computed once. Selection passes
//! then keep the best ranks strictly after the frontier ([`Selector::pass`]), the kept ranks are
//! checked in rank order ([`Selector::check`]), and file-match hits are rendered
//! ([`render`]).
//!
//! The frontier starts at the request's position and is the rank of the last committed
//! candidate: a rejection is committed when its check ends, a hit when it is rendered and added
//! to the page. A pass keeps `page_size + 1` ranks when the candidate sets are exact, doubled on
//! each further pass; otherwise the first pass keeps four times that, and each further pass at
//! least twice as many as the pass before and twice the candidates that hold the hits still
//! needed for a full page and one more at the rate of hits among the candidates checked so far.
//! A pass keeps at most [`MAX_KEPT`] ranks. When the kept ranks run out before the page is full
//! and the pass saw more, the next pass selects after the frontier. Once the page is full, the
//! search goes on through the ranks it keeps, without another pass, to learn whether another hit
//! exists: rejections are still committed, and the first further hit ends the search without
//! being committed or rendered.
//!
//! Repository results: the repositories of the admitted shards are taken in repository order
//! after the frontier, without scoring, statistics or module ranking, and each is checked until
//! a file of it is a hit ([`check::repository_hit`]). A repository is committed when its result
//! is added or its candidates end; once the page is full, the first further repository with a
//! hit ends the search without being committed.
//!
//! With a [`WorkerPool`], the term factors are computed per repository and each selection pass
//! scores per shard on the calling thread and on extra workers ([`super::select`]), and once the
//! search has committed a candidate, the checks of the kept candidates that hold the hits still
//! needed for a full page and one more, at the rate of hits among the candidates checked so far,
//! run ahead of their commit over the shards of those candidates ([`Selector::ahead`]).
//! Rendering and commits stay on the calling thread in rank order, so a search that no stop ends
//! returns the same page with any worker count, with at least the work units of the search
//! without workers: the checks a run evaluates after the search ends, and those repeated at the
//! commit, add to them. Repository results run on the calling thread.
//!
//! `next` is the frontier, `None` when the candidates ran out and the search saw no more. A stop
//! by the work, the deadline, cancellation or the response size before the search commits a
//! candidate, the module ranking, the term factors and the first pass included, fails with
//! [`SearchError::NoProgress`]; a later stop, also one while a hit is rendered, returns the page
//! so far and `next`, and the pass it interrupts is discarded.
use super::check::{self, Ahead};
use super::render::{self, FormTable};
use super::select::{Kept, Selection, Selector};
use super::*;
use corfedo_discovery::{
    DiscoveryError, ModuleQuery, ModuleRanking, ModuleStatistics, PinnedBuilds, RankedModule,
};
use std::borrow::Cow;

/// Where a search's module ranking comes from.
#[derive(Clone, Copy)]
pub enum ModuleSource<'a> {
    /// The node's module index ranks the request's pinned builds alone
    /// ([`PinnedBuilds::rank`]) for a query with a module text; a pinned build whose partition
    /// 0 it does not hold fails the search with [`SearchError::MissingBuilds`] before it spends
    /// any work.
    Index(&'a DiscoverySnapshot),
    /// The node's modules of a ranking across nodes, each with its rank in the whole ranking:
    /// the modules of the request's pinned repositories in the cut of the candidates every node
    /// returned for the statistics of all of them. The node ranks nothing and reads no module
    /// index; the ranks apply whether or not the query has a module text, and an empty list
    /// gives no file a module rank. At most [`MODULE_DEPTH`] modules, each rank below it, ranks
    /// strictly ascending in list order, no module twice and every module of a pinned
    /// repository; otherwise the search is invalid.
    Ranked(&'a [ModuleRank]),
}

/// A module of a module ranking with its rank, 0 for the first module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRank {
    pub key: ModuleKey,
    pub rank: u32,
}

/// The most ranks a selection pass keeps.
const MAX_KEPT: usize = 65_536;

impl SearchEngine {
    /// Runs a search for file, file-name or repository results, as `options.result_type`
    /// selects; the module ranking of file results comes from `modules`, over the request's
    /// pinned builds, when the query has a module text, and fails with
    /// [`SearchError::MissingBuilds`], before it spends any work, when `modules` does not hold a
    /// pinned build's partition 0.
    /// The request's position must be of its result type. The caller's `deadline`
    /// includes queueing and preparation time; the request's own deadline also applies.
    pub fn search_until(
        &self,
        modules: Option<&DiscoverySnapshot>,
        request: SearchRequest,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> Result<SearchPage, SearchError> {
        self.search_with_workers(modules, request, cancellation, deadline, None)
    }

    /// Runs a [search](Self::search_until) on the calling thread and on extra workers from
    /// `workers`: the statistics per repository, the selection passes per shard and, once the
    /// step has committed a candidate, the checks of the kept candidates ahead of their commit.
    /// A step that no stop ends returns the same page, `next` and partial reasons with any
    /// worker count.
    pub fn search_with_workers(
        &self,
        modules: Option<&DiscoverySnapshot>,
        request: SearchRequest,
        cancellation: Cancellation,
        deadline: Instant,
        workers: Option<&WorkerPool>,
    ) -> Result<SearchPage, SearchError> {
        self.search_with_modules(
            modules.map(ModuleSource::Index),
            request,
            cancellation,
            deadline,
            workers,
        )
    }

    /// Runs a [search](Self::search_with_workers) whose module ranking comes from `modules`.
    pub fn search_with_modules(
        &self,
        modules: Option<ModuleSource<'_>>,
        request: SearchRequest,
        cancellation: Cancellation,
        deadline: Instant,
        workers: Option<&WorkerPool>,
    ) -> Result<SearchPage, SearchError> {
        let started = Instant::now();
        validate_scope(&request.scope)?;
        request.options.validate()?;
        request.budget.validate()?;
        // The pins in repository order; an invalid pin fails the search where its shards are
        // selected.
        let builds = validate_builds(&request.scope, &request.builds);
        if let Some(ModuleSource::Ranked(ranked)) = modules {
            validate_module_ranking(ranked, &request.builds, builds.as_deref().ok())?;
        }
        let result_type = request.options.result_type;
        let (after, after_repository) = match (request.after, result_type) {
            (None, _) => (None, None),
            (Some(SearchPosition::FileMatch(rank)), ResultType::FileMatch)
            | (Some(SearchPosition::FileName(rank)), ResultType::FileName) => (Some(rank), None),
            (Some(SearchPosition::Repository(rank)), ResultType::Repository)
                if rank.relevance == 0 =>
            {
                (None, Some(rank.identity))
            }
            _ => return Err(SearchError::Invalid("search position")),
        };
        let plan = match request.query {
            QueryInput::Raw(ast) => QueryPlan::new(ast),
            QueryInput::Prepared(query) => QueryPlan::from_prepared(query),
        }?;
        let snapshot = self.registry.snapshot(request.scope.tenant_id());
        let builds = builds?;
        let shards = select_builds(&snapshot, &builds)?;
        // The pinned builds the node ranks modules over, resolved before any work is spent: for
        // file results of a query with a module text and without a supplied ranking.
        let pinned = match modules {
            Some(ModuleSource::Index(modules))
                if result_type != ResultType::Repository
                    && !plan.query().module_text().is_empty() =>
            {
                Some(pinned_builds(modules, &request.scope, &builds)?)
            }
            _ => None,
        };
        let mut meter = WorkMeter::with_deadline(
            request.budget,
            cancellation,
            deadline
                .min(started + std::time::Duration::from_millis(request.budget.deadline_ms.into())),
        )?;
        let Some((admitted, pruned)) = candidate_shards(&plan, &snapshot, &shards, &mut meter)
        else {
            return Err(no_progress(meter.finish(), 0));
        };
        // The page's unsearched texts take their bytes of the response before any result.
        let unsearched = unsearched_bytes(plan.query().unsearched_texts());
        if result_type == ResultType::Repository {
            let mut page = Page::new(&request.options, after_repository, unsearched);
            let run = page.repositories(&plan, &admitted, &mut meter);
            return page.finish(&plan, run, meter, pruned, |identity| {
                SearchPosition::Repository(RepositoryRank {
                    relevance: 0,
                    identity,
                })
            });
        }
        let query = plan.query();
        // A supplied ranking applies whatever the module text; the node ranks only a query with
        // one.
        let ranked: Cow<[ModuleRank]> = match (modules, pinned) {
            (Some(ModuleSource::Ranked(ranked)), _) => Cow::Borrowed(ranked),
            (_, None) => Cow::Borrowed(&[]),
            (_, Some(pinned)) => {
                let module_query =
                    ModuleQuery::new(query.module_text(), query.trait_preference().tests);
                match pinned.rank(&module_query, &mut meter) {
                    ModuleRanking::Ranked(ranked) => Cow::Owned(
                        (ranked.into_iter().enumerate())
                            .map(|(rank, m)| ModuleRank {
                                key: m.key,
                                rank: rank as u32,
                            })
                            .collect(),
                    ),
                    ModuleRanking::Stopped => return Err(no_progress(meter.finish(), pruned)),
                }
            }
        };
        let Some(selector) = Selector::new(
            &plan,
            &shards,
            admitted,
            &ranked,
            workers,
            request.scope.tenant_id(),
            &mut meter,
        ) else {
            return Err(no_progress(meter.finish(), pruned));
        };
        // File-match hits are rendered with the table of the ranking terms' forms, whose
        // preparation is reserved before it is built.
        let terms = if result_type == ResultType::FileMatch {
            let captured = plan.captured_terms(selector.forms());
            if !meter.spend(FormTable::preparation_units(selector.forms(), captured)) {
                return Err(no_progress(meter.finish(), pruned));
            }
            Some(FormTable::new(selector.forms(), captured))
        } else {
            None
        };
        let mut page = Page::new(&request.options, after, unsearched);
        let run = page.files(&selector, terms.as_ref(), &mut meter);
        let position = match result_type {
            ResultType::FileName => SearchPosition::FileName,
            _ => SearchPosition::FileMatch,
        };
        page.finish(&plan, run?, meter, pruned, position)
    }
}

impl SearchEngine {
    /// Round 1 of a module ranking across nodes: the statistics of the request's pinned builds
    /// on this node ([`PinnedBuilds::statistics`]) for `query`, the request query's module text
    /// and test preference prepared for ranking ([`ModuleQuery::new`]), and the step's
    /// execution. Fails with [`SearchError::MissingBuilds`], before it spends any work, when the
    /// module index does not hold the partition 0 of a pinned build, and with
    /// [`SearchError::NoProgress`] when a stop ends it.
    pub fn module_statistics(
        &self,
        modules: &DiscoverySnapshot,
        request: &SearchRequest,
        query: &ModuleQuery,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> Result<(ModuleStatistics, ExecutionSummary), SearchError> {
        let (pinned, mut meter) = module_step(modules, request, cancellation, deadline)?;
        match pinned.statistics(query, &mut meter) {
            Some(statistics) => Ok((statistics, meter.finish())),
            None => Err(no_progress(meter.finish(), 0)),
        }
    }

    /// Round 2 of a module ranking across nodes: the first modules of the request's pinned
    /// builds on this node for `query`, prepared as [`Self::module_statistics`] takes it, with
    /// their scores, scored with `statistics`, the sum of every node's round 1
    /// ([`PinnedBuilds::candidates`]); the caller cuts the nodes' candidates with
    /// [`corfedo_discovery::cut_modules`] and passes the cut to each node's search as
    /// [`ModuleSource::Ranked`]. Fails as [`Self::module_statistics`] does.
    pub fn module_candidates(
        &self,
        modules: &DiscoverySnapshot,
        request: &SearchRequest,
        query: &ModuleQuery,
        statistics: &ModuleStatistics,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> Result<(Vec<RankedModule>, ExecutionSummary), SearchError> {
        let (pinned, mut meter) = module_step(modules, request, cancellation, deadline)?;
        match pinned
            .candidates(query, statistics, &mut meter)
            .map_err(SearchError::Discovery)?
        {
            Some(candidates) => Ok((candidates, meter.finish())),
            None => Err(no_progress(meter.finish(), 0)),
        }
    }
}

/// Checks a supplied module ranking `ranked` of a request that pins `builds`, given in
/// repository order as `sorted` when they are valid: at most [`MODULE_DEPTH`] modules, each rank
/// below it, ranks strictly ascending, no module twice, and every module of a pinned repository.
fn validate_module_ranking(
    ranked: &[ModuleRank],
    builds: &[BuildPin],
    sorted: Option<&[&BuildPin]>,
) -> Result<(), SearchError> {
    if ranked.is_empty() {
        return Ok(());
    }
    if ranked.len() > MODULE_DEPTH {
        return Err(SearchError::Invalid("module ranking size"));
    }
    if ranked.iter().any(|m| m.rank as usize >= MODULE_DEPTH) {
        return Err(SearchError::Invalid("module rank"));
    }
    if ranked.windows(2).any(|w| w[0].rank >= w[1].rank) {
        return Err(SearchError::Invalid("module rank order"));
    }
    let mut keys: Vec<&ModuleKey> = ranked.iter().map(|m| &m.key).collect();
    keys.sort_unstable();
    if keys.windows(2).any(|w| w[0] == w[1]) {
        return Err(SearchError::Invalid("duplicate ranked module"));
    }
    let unpinned = match sorted {
        Some(sorted) => (keys.iter())
            .any(|k| (sorted.binary_search_by_key(&k.repository_id, |b| b.repository_id)).is_err()),
        None => {
            let mut pinned: Vec<RepositoryId> = builds.iter().map(|b| b.repository_id).collect();
            pinned.sort_unstable();
            (keys.iter()).any(|k| pinned.binary_search(&k.repository_id).is_err())
        }
    };
    if unpinned {
        return Err(SearchError::Invalid("ranked module repository"));
    }
    Ok(())
}

/// The pinned builds `builds`, pins that [`validate_builds`] returned, of a request with `scope`
/// in the module index `modules`.
fn pinned_builds<'s>(
    modules: &'s DiscoverySnapshot,
    scope: &ReadScope,
    builds: &[&BuildPin],
) -> Result<PinnedBuilds<'s>, SearchError> {
    if modules.tenant_id() != scope.tenant_id() {
        return Err(SearchError::Invalid("module ranking scope"));
    }
    modules
        .pinned(scope.tenant_id(), builds)
        .map_err(|error| match error {
            DiscoveryError::MissingBuilds => SearchError::MissingBuilds,
            error => SearchError::Discovery(error),
        })
}

/// A module ranking round's pinned builds in the module index `modules` and meter: the request's
/// scope, builds, budget and query are checked, the pinned builds are resolved
/// ([`SearchError::MissingBuilds`] before any work is spent), and the query plan's preparation
/// units are spent, as a search spends them; [`SearchError::NoProgress`] when the meter stops
/// there.
fn module_step<'s>(
    modules: &'s DiscoverySnapshot,
    request: &SearchRequest,
    cancellation: Cancellation,
    deadline: Instant,
) -> Result<(PinnedBuilds<'s>, WorkMeter), SearchError> {
    let started = Instant::now();
    validate_scope(&request.scope)?;
    request.budget.validate()?;
    let builds = validate_builds(&request.scope, &request.builds)?;
    let plan = match request.query.clone() {
        QueryInput::Raw(ast) => QueryPlan::new(ast),
        QueryInput::Prepared(query) => QueryPlan::from_prepared(query),
    }?;
    let pinned = pinned_builds(modules, &request.scope, &builds)?;
    let mut meter = WorkMeter::with_deadline(
        request.budget,
        cancellation,
        deadline.min(started + std::time::Duration::from_millis(request.budget.deadline_ms.into())),
    )?;
    if !meter.spend(plan.preparation_units()) {
        return Err(no_progress(meter.finish(), 0));
    }
    Ok((pinned, meter))
}

/// A search's page as it commits candidates, with the position type `P` of its frontier.
struct Page<'s, P> {
    options: &'s SearchOptions,
    results: Vec<SearchResult>,
    /// The position of the last committed candidate, or the request's position.
    frontier: Option<P>,
    /// Whether the search committed a candidate.
    committed: bool,
    room: ResponseRoom,
}

impl<'s, P: Clone> Page<'s, P> {
    /// A page without results whose rows take the response beside the `unsearched` bytes of
    /// its unsearched texts.
    fn new(options: &'s SearchOptions, after: Option<P>, unsearched: usize) -> Self {
        Self {
            options,
            results: Vec::new(),
            frontier: after,
            committed: false,
            room: ResponseRoom::beside(unsearched),
        }
    }

    fn commit(&mut self, position: P) {
        self.frontier = Some(position);
        self.committed = true;
    }

    /// The search's page of `plan` from `run`, the page's `next` or `None` when a stop ended it:
    /// the page and its `next`, the frontier after a stop, or no progress when a stop came before
    /// the search committed a candidate.
    fn finish(
        self,
        plan: &QueryPlan,
        run: Option<Option<P>>,
        mut meter: WorkMeter,
        pruned: u64,
        position: impl Fn(P) -> SearchPosition,
    ) -> Result<SearchPage, SearchError> {
        let next = match run {
            Some(next) => next,
            None if self.committed => self.frontier,
            None => return Err(no_progress(meter.finish(), pruned)),
        };
        meter.summary_mut().retained_results = self.results.len();
        Ok(SearchPage {
            results: self.results,
            execution: meter.finish(),
            next: next.map(position),
            shards_pruned: pruned,
            unsearched_texts: plan.query().unsearched_texts().to_vec(),
        })
    }
}

impl Page<'_, RankKey> {
    /// Selects, checks and renders until the page ends: its `next`, or `None` when a stop ended
    /// it. File-match hits are rendered with the ranking terms' `terms`. With a pool that fans
    /// out, once a candidate is committed, the checks of the kept candidates that hold the hits
    /// still needed for a full page and one more, at the rate of hits among the candidates
    /// checked so far, run ahead of their commit.
    fn files(
        &mut self,
        selector: &Selector<'_>,
        terms: Option<&FormTable>,
        meter: &mut WorkMeter,
    ) -> Result<Option<Option<RankKey>>, SearchError> {
        let (exact, page_size) = (selector.exact(), self.options.page_size);
        let max_file_bytes = self.options.max_file_bytes;
        let ahead = !exact && selector.workers.is_some_and(|w| w.fan_out().is_some());
        let mut bound = ((page_size + 1) * if exact { 1 } else { 4 }).min(MAX_KEPT);
        // The candidates the search has checked and the hits among them.
        let (mut checked, mut hits) = (0usize, 0usize);
        loop {
            let Some(Selection {
                kept,
                more,
                mut contexts,
            }) = selector.pass(self.frontier.as_ref(), bound, !exact, meter)
            else {
                return Ok(None);
            };
            let mut run = Ahead::default();
            for (i, candidate) in kept.iter().enumerate() {
                // A hit that goes on the page is rendered: the ranges its evaluation captures
                // are kept for it.
                let rendering = terms.filter(|_| {
                    self.results.len() < page_size && selector.renders(candidate, max_file_bytes)
                });
                if ahead && self.committed && !run.covers(i) {
                    let needed = page_size + 1 - self.results.len();
                    let len = needed.saturating_mul(checked).div_ceil(hits.max(1));
                    let capture = terms.is_some() && self.results.len() < page_size;
                    let end = kept.len().min(i.saturating_add(len.max(1)));
                    run = selector.ahead(
                        &mut contexts,
                        &kept[i..end],
                        i,
                        max_file_bytes,
                        capture,
                        meter,
                    );
                }
                let mut ranges = Vec::new();
                let ahead = run.take(i, rendering.is_some());
                let hit = match ahead.result {
                    Some((hit, captured)) => {
                        for reason in ahead.marks {
                            meter.summary_mut().mark(reason);
                        }
                        ranges = captured;
                        hit
                    }
                    None => {
                        let Some(hit) = selector.check(
                            &mut contexts,
                            candidate,
                            max_file_bytes,
                            rendering.is_some(),
                            &mut ranges,
                            meter,
                        ) else {
                            // The step without a pool would have made the marks of the
                            // evaluation ahead before this stop.
                            for reason in ahead.marks {
                                meter.summary_mut().mark(reason);
                            }
                            return Ok(None);
                        };
                        hit
                    }
                };
                checked += 1;
                hits += usize::from(hit);
                if !hit {
                    self.commit(candidate.rank.clone());
                    continue;
                }
                if self.results.len() == page_size {
                    return Ok(Some(self.frontier.clone()));
                }
                let Some(hit) = self.hit(selector, candidate, rendering, ranges, meter)? else {
                    return Ok(None);
                };
                self.results.push(SearchResult::File(hit));
                self.commit(candidate.rank.clone());
            }
            if !more {
                return Ok(Some(None));
            }
            if self.results.len() == page_size {
                return Ok(Some(self.frontier.clone()));
            }
            bound = if exact {
                bound * 2
            } else {
                next_bound(bound, page_size + 1 - self.results.len(), checked, hits)
            }
            .min(MAX_KEPT);
        }
    }

    /// The page row of `kept`, a hit: its rank, file reference, length, language and, with
    /// `terms`, its content match from the token-start occurrences of the ranking terms with a
    /// content count in it and the plan's captured `ranges`. The row's bytes are admitted to the
    /// response and charged after the rendering and before the row is built; `None` when they do
    /// not fit or the work stopped.
    fn hit(
        &mut self,
        selector: &Selector<'_>,
        kept: &Kept,
        terms: Option<&FormTable>,
        mut ranges: Vec<ByteRange>,
        meter: &mut WorkMeter,
    ) -> Result<Option<SearchHit>, SearchError> {
        let shard = selector.shards[kept.shard];
        let file = shard.reader.file(kept.rank.identity.file.file_ordinal);
        let content_match = match terms {
            None => None,
            Some(terms) => {
                if terms
                    .occurrences(kept.contents, file.searchable_content(), meter, &mut ranges)
                    .is_none()
                {
                    return Ok(None);
                }
                match render::content_match(&shard.reader, file, ranges, self.options, meter)? {
                    Some(content) => content,
                    None => return Ok(None),
                }
            }
        };
        let row = file.path().len()
            + file.language().len()
            + HIT_OVERHEAD_BYTES
            + content_match.as_ref().map_or(0, content_bytes);
        if !self.room.admit_row(row, meter) {
            return Ok(None);
        }
        Ok(Some(SearchHit {
            rank: kept.rank.clone(),
            file: FileReference {
                build: BuildPin::from(shard.reference().content()),
                path: RepositoryPath::new(file.path().into()).expect("admitted path"),
            },
            file_length: file.size_bytes(),
            language: file.language().into(),
            content_match,
        }))
    }
}

/// The bound of the pass after one that kept `bound` ranks of inexact candidate sets, when
/// `needed` more hits fill the page and show whether another follows and `hits` of the `checked`
/// candidates were hits: at least twice `bound`, and twice the candidates that hold `needed` hits
/// at that rate.
fn next_bound(bound: usize, needed: usize, checked: usize, hits: usize) -> usize {
    let expected = needed.saturating_mul(checked).div_ceil(hits.max(1));
    (bound * 2).max(expected.saturating_mul(2))
}

impl Page<'_, RepositoryId> {
    /// Checks the repositories of `shards`, the admitted shards in position order, after the
    /// frontier until the page ends: its `next`, or `None` when a stop ended it.
    fn repositories(
        &mut self,
        plan: &QueryPlan,
        shards: &[&LoadedShard],
        meter: &mut WorkMeter,
    ) -> Option<Option<RepositoryId>> {
        let (exact, page_size) = (plan.exact_sets(), self.options.page_size);
        for build in shards.chunk_by(|a, b| shard_position(a).0 == shard_position(b).0) {
            let repository = shard_position(build[0]).0;
            if self.frontier.is_some_and(|f| repository <= f) {
                continue;
            }
            if !check::repository_hit(plan, build, exact, self.options.max_file_bytes, meter)? {
                self.commit(repository);
                continue;
            }
            if self.results.len() == page_size {
                return Some(self.frontier);
            }
            if !self.room.admit_row(HIT_OVERHEAD_BYTES, meter) {
                return None;
            }
            self.results.push(SearchResult::Repository(RepositoryRank {
                relevance: 0,
                identity: repository,
            }));
            self.commit(repository);
        }
        Some(None)
    }
}
