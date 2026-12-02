//! Search. The query is prepared and planned and the superindex admits shards.
//!
//! File and file-name results: the module ranking of the read scope runs once when the query has
//! a module text, and the term factors of each repository are computed once. Selection passes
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
use corfedo_discovery::ModuleRanking;

/// The most ranks a selection pass keeps.
const MAX_KEPT: usize = 65_536;

impl SearchEngine {
    /// Runs a search for file, file-name or repository results, as `options.result_type`
    /// selects; the module ranking of file results comes from `modules` when the query has a
    /// module text. The request's position must be of its result type. The caller's `deadline`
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
        let started = Instant::now();
        validate_scope(&request.scope)?;
        request.options.validate()?;
        request.budget.validate()?;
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
        let shards = select(&snapshot, &request.scope, &request.builds)?;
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
        let ranked = match modules.filter(|_| !query.module_text().is_empty()) {
            None => Vec::new(),
            Some(modules) => {
                // Over the read scope, which every request of one search shares whatever its pins.
                match modules
                    .rank_modules(
                        &request.scope,
                        query.module_text(),
                        query.trait_preference().tests,
                        &mut meter,
                    )
                    .map_err(SearchError::Discovery)?
                {
                    ModuleRanking::Ranked(ranked) => ranked,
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
