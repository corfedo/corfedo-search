//! Checks of candidates. A candidate of an exact set is a hit. Any other is evaluated by the
//! plan's file evaluator, with text nodes from token postings: true is a hit, false and unknown
//! are rejections. Kept candidates are checked in rank order in the context their selection pass
//! kept; a repository's candidates in position order until one is a hit ([`repository_hit`]).
//!
//! With a [`WorkerPool`], once the step has committed a candidate, a run of the kept candidates
//! that follow is evaluated ahead ([`Selector::ahead`]): the run's shards are dealt to the calling
//! thread and to extra workers, each thread evaluating a shard's candidates of the run in rank
//! order in the shard's context, as the calling thread would. The step commits the results in
//! rank order; a candidate whose evaluation ahead stopped, captured otherwise than its commit
//! needs, or is a hit whose ranges the run did not keep ([`RUN_RANGES`]), is evaluated again on
//! the calling thread. A result does not depend on the thread that evaluated it, so a step's page
//! does not depend on the pool unless a stop ends the step. When the evaluation again stops, the
//! step reports the marks of the evaluation ahead too.
//!
//! Work units: as the evaluator charges them and its capture charges it.
use super::render::RENDER_RANGES;
use super::select::{Kept, Selector};
use super::walk::{fan_out_size, take_skip, take_stop_reasons};
use super::*;
use crate::plan::ShardContext;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The captured ranges a run of checks ahead keeps, over all its candidates, 16 MiB. A hit's
/// capture holds at most [`RENDER_RANGES`] ranges and one more (1 MiB), so a run keeps the
/// ranges of at least 15 such hits beside the one each of its threads is evaluating. A hit whose
/// ranges would take the run over keeps its truth only and is evaluated again when it is
/// rendered.
pub(super) const RUN_RANGES: usize = 1 << 20;

/// A kept candidate's evaluation ahead of its commit.
struct Checked {
    /// Whether the evaluation captured the ranges of a hit.
    capture: bool,
    /// Whether it is a hit, with its captured ranges unless the run did not keep them; `None`
    /// when the evaluation stopped.
    result: Option<(bool, Option<Vec<ByteRange>>)>,
    /// The file-policy skip and stop reasons the evaluation marked.
    marks: Vec<PartialReason>,
}

/// What the commit of a kept candidate takes from a run.
pub(super) struct Taken {
    /// Whether it is a hit and its captured ranges, when its evaluation ahead serves the commit.
    pub(super) result: Option<(bool, Vec<ByteRange>)>,
    /// The marks of its evaluation ahead: to be reported when it serves the commit, or when the
    /// calling thread's evaluation again stops.
    pub(super) marks: Vec<PartialReason>,
}

/// The evaluations of a run of kept candidates: per candidate from the run's first, its
/// evaluation when it ended or stopped.
#[derive(Default)]
pub(super) struct Ahead {
    start: usize,
    checks: Vec<Option<Checked>>,
}

impl Ahead {
    /// Whether kept candidate `i` is in the run.
    pub(super) fn covers(&self, i: usize) -> bool {
        (self.start..self.start + self.checks.len()).contains(&i)
    }

    /// What the commit of kept candidate `i`, which captures as `capture` asks, takes from the
    /// run: its result when its evaluation ended, captured as asked and, for a captured hit,
    /// kept its ranges; and the marks of its evaluation.
    pub(super) fn take(&mut self, i: usize, capture: bool) -> Taken {
        let Some(checked) = self
            .covers(i)
            .then(|| self.checks[i - self.start].take())
            .flatten()
        else {
            return Taken {
                result: None,
                marks: Vec::new(),
            };
        };
        let result = match checked.result {
            Some((hit, ranges)) if checked.capture == capture => match (hit, ranges) {
                (false, _) => Some((false, Vec::new())),
                (true, Some(ranges)) => Some((true, ranges)),
                (true, None) => None,
            },
            _ => None,
        };
        Taken {
            result,
            marks: checked.marks,
        }
    }
}

/// A shard's candidates of a run, as one thread evaluates them: the shard's index, its context
/// and the candidates' indexes in the run, ascending.
type Job<'a> = (usize, ShardContext<'a>, Vec<usize>);

impl<'a> Selector<'a> {
    /// Whether `kept`, a candidate of the selection pass whose shard contexts are `contexts`, is
    /// a hit; `None` when the work stopped. With `capture`, the evaluation captures the ranges
    /// of a hit as the plan captures them, the first [`RENDER_RANGES`] and the start of the next
    /// when there are more, which are added to `ranges`. A tree with exact
    /// candidate sets has no content or symbol-name leaf, so its hits have no captured ranges.
    pub(super) fn check(
        &self,
        contexts: &mut [Option<ShardContext<'a>>],
        kept: &Kept,
        max_file_bytes: usize,
        capture: bool,
        ranges: &mut Vec<ByteRange>,
        meter: &mut WorkMeter,
    ) -> Option<bool> {
        if self.exact() {
            return Some(true);
        }
        let context = contexts[kept.shard]
            .as_mut()
            .expect("the context of a kept candidate's shard");
        self.evaluate(context, kept, max_file_bytes, capture, ranges, meter)
    }

    fn evaluate(
        &self,
        context: &mut ShardContext<'a>,
        kept: &Kept,
        max_file_bytes: usize,
        capture: bool,
        ranges: &mut Vec<ByteRange>,
        meter: &mut WorkMeter,
    ) -> Option<bool> {
        let mut evaluator = self.plan.file_evaluator(
            context,
            kept.rank.identity.file.file_ordinal,
            max_file_bytes,
            capture,
        );
        if !evaluator.evaluate(meter)? {
            return Some(false);
        }
        if capture {
            evaluator.capture(RENDER_RANGES, ranges, meter)?;
        }
        Some(true)
    }

    /// Whether the stored content of `kept` is within `max_file_bytes`, so a hit of it has
    /// ranges to render.
    pub(super) fn renders(&self, kept: &Kept, max_file_bytes: usize) -> bool {
        let reader = &self.shards[kept.shard].reader;
        let file = reader.file(kept.rank.identity.file.file_ordinal);
        file.content_len() as usize <= max_file_bytes
    }

    /// Evaluates the candidates of `run`, the kept candidates from index `start` of a selection
    /// pass whose shard contexts are `contexts`, ahead of their commit. A candidate's evaluation
    /// captures with `capture` when its content is within `max_file_bytes`. Each shard of the run
    /// is one item of the pool's scan: the thread that takes it takes its context and evaluates
    /// its candidates of the run in rank order, and the context returns to `contexts` after the
    /// scan. A stop ends a thread's shard there, and a thread that sees it evaluates no
    /// candidate of the run after the first one stopped. The threads meter with forks of
    /// `meter`, without the stops and file-policy skips they mark: the commit marks a used
    /// evaluation's skip, and the calling thread evaluates a stopped candidate again. A run
    /// within one shard is not evaluated ahead.
    pub(super) fn ahead(
        &self,
        contexts: &mut [Option<ShardContext<'a>>],
        run: &[Kept],
        start: usize,
        max_file_bytes: usize,
        capture: bool,
        meter: &mut WorkMeter,
    ) -> Ahead {
        let mut ahead = Ahead {
            start,
            checks: (0..run.len()).map(|_| None).collect(),
        };
        let mut order: Vec<usize> = (0..run.len()).collect();
        order.sort_unstable_by_key(|&k| (run[k].shard, k));
        let mut jobs: Vec<Job<'a>> = order
            .chunk_by(|a, b| run[*a].shard == run[*b].shard)
            .map(|candidates| {
                let s = run[candidates[0]].shard;
                let context = contexts[s].take().expect("the context of a kept shard");
                (s, context, candidates.to_vec())
            })
            .collect();
        if jobs.len() < 2 {
            for (s, context, _) in jobs {
                contexts[s] = Some(context);
            }
            return ahead;
        }
        // The shard of the earliest candidate first, as the commit needs them.
        jobs.sort_unstable_by_key(|(_, _, candidates)| candidates[0]);
        let jobs: Vec<Mutex<Option<Job<'a>>>> =
            jobs.into_iter().map(|job| Mutex::new(Some(job))).collect();
        let cut = AtomicUsize::new(usize::MAX);
        // The ranges the run may still keep.
        let room = AtomicUsize::new(RUN_RANGES);
        let thread = |items: &mut dyn Items, meter: &mut WorkMeter| {
            let mut done = Vec::new();
            while let Some(j) = items.next() {
                let (s, mut context, candidates) = jobs[j]
                    .lock()
                    .expect("run-ahead job")
                    .take()
                    .expect("an untaken job");
                let shard = self.shards[s];
                items.prepared(&|| fan_out_size(shard, candidates.len() as u32, 0), meter);
                let mut checks = Vec::with_capacity(candidates.len());
                for &k in &candidates {
                    if k >= cut.load(Ordering::Acquire) {
                        break;
                    }
                    let kept = &run[k];
                    let capture = capture && self.renders(kept, max_file_bytes);
                    let mut ranges = Vec::new();
                    let hit = self.evaluate(
                        &mut context,
                        kept,
                        max_file_bytes,
                        capture,
                        &mut ranges,
                        meter,
                    );
                    let mut marks = Vec::new();
                    if take_skip(meter) {
                        marks.push(PartialReason::FilePolicySkip);
                    }
                    let Some(hit) = hit else {
                        marks.extend(take_stop_reasons(meter));
                        checks.push((
                            k,
                            Checked {
                                capture,
                                result: None,
                                marks,
                            },
                        ));
                        cut.fetch_min(k, Ordering::AcqRel);
                        break;
                    };
                    let kept = room
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                            n.checked_sub(ranges.len())
                        })
                        .is_ok();
                    checks.push((
                        k,
                        Checked {
                            capture,
                            result: Some((hit, kept.then_some(ranges))),
                            marks,
                        },
                    ));
                }
                done.push((s, context, checks));
            }
            done
        };
        // The stops and skips the threads mark are taken off their forks before the join, so
        // `meter` gets their units only.
        let mut fork = meter.fork(1).pop().expect("run-ahead fork");
        let partials =
            crate::workers::scan(self.workers, self.tenant, jobs.len(), &mut fork, thread);
        meter.join([fork]);
        for (s, context, checks) in partials.into_iter().flatten() {
            contexts[s] = Some(context);
            for (k, checked) in checks {
                ahead.checks[k] = Some(checked);
            }
        }
        ahead
    }
}

/// Whether a file of `shards`, the admitted shards of one repository in position order, is a
/// hit of `plan`: its candidates are taken in position order, one unit each reserved before it,
/// and the first candidate of an exact set (`exact`) or the first the evaluator finds true is
/// the hit; `None` when the work stopped. A shard is examined when its candidates are needed.
pub(super) fn repository_hit(
    plan: &QueryPlan,
    shards: &[&LoadedShard],
    exact: bool,
    max_file_bytes: usize,
    meter: &mut WorkMeter,
) -> Option<bool> {
    for shard in shards {
        meter.summary_mut().artifacts_examined += 1;
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| c.shard_files_touched += 1);
        let mut context = plan.shard_context(&shard.reader);
        let candidates = plan.candidates(&mut context, meter)?.files;
        for ordinal in candidates.iter() {
            if !meter.spend(1) {
                return None;
            }
            if exact
                || plan
                    .file_evaluator(&mut context, ordinal, max_file_bytes, false)
                    .evaluate(meter)?
            {
                return Some(true);
            }
        }
    }
    Some(false)
}
