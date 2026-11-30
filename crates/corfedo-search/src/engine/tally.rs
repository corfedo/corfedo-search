//! Tally: counts the files a file-match search of the same query returns, per repository and per
//! language, as a continuable walk.
//!
//! The walk has one pass and no ranking: the selected shards in position order and their
//! candidates by ascending ordinal. The candidates are the query plan's candidate set per shard:
//! the files of an exact set count from the set, without evaluation, and the candidates of any
//! other set count when the plan's file evaluator finds the tree true for them (text nodes from
//! token postings). The calling thread takes the shards in that order and, once the step has
//! dealt with a candidate after its position, extra workers from a [`WorkerPool`] take the
//! following ones. Each shard's counts are merged in position order up to the furthest point at
//! which the walk is contiguously complete, which is the step's `next`.
//!
//! Work units, each reserved before the work it pays for: the query's preparation and the
//! shards' candidate sets as the search charges them; a unit per candidate that is evaluated,
//! and its evaluation; [`TALLY_FILE_UNITS`] per counted file, reserved before its record is read
//! when it belongs to an exact set; and [`TALLY_ENTRY_UNITS`] per repository or language entry a
//! shard creates, a language entry with its label's bytes.
use super::walk::{self, End, Walk, fan_out_size, key, take_skip};
use super::*;
use crate::plan::ShardContext;
use crate::plan::sets::Candidates;

/// The response bytes a step's repository and language entries may take beside its unsearched
/// texts of `unsearched` bytes.
const fn entry_room(unsearched: usize) -> usize {
    MAX_RESPONSE_BYTES - TALLY_OVERHEAD_BYTES - unsearched
}
// The entries of one shard always fit, also beside the largest list of unsearched texts: one
// repository and at most 1,024 language labels of at most 128 bytes, the shard format's bounds.
// So the first shard of a step never stops it for the response size.
const _: () =
    assert!(TALLY_ENTRY_BYTES * (1 + 1024) + 1024 * 128 <= entry_room(MAX_UNSEARCHED_BYTES));

impl SearchEngine {
    /// Runs one step of a tally on the calling thread and on extra workers from `workers` once
    /// the step has progressed and its prepared shards call for them. A step that no stop ends
    /// does not depend on the worker count.
    pub fn tally_with_workers(
        &self,
        request: TallyRequest,
        cancellation: Cancellation,
        deadline: Instant,
        workers: Option<&WorkerPool>,
    ) -> Result<TallyStep, SearchError> {
        let started = Instant::now();
        validate_scope(&request.scope)?;
        if request.max_file_bytes == 0
            || request.max_file_bytes > corfedo_shard::MAX_FILE_CONTENT_BYTES
        {
            return Err(SearchError::Invalid("tally file policy"));
        }
        request.budget.validate()?;
        let plan = match request.query {
            QueryInput::Raw(ast) => QueryPlan::new(ast)?,
            QueryInput::Prepared(query) => QueryPlan::from_prepared(query)?,
        };
        let snapshot = self.registry.snapshot(request.scope.tenant_id());
        let shards = select(&snapshot, &request.scope, &request.builds)?;
        let mut meter = WorkMeter::with_deadline(
            request.budget,
            cancellation,
            deadline
                .min(started + std::time::Duration::from_millis(request.budget.deadline_ms.into())),
        )?;
        let Some((selected, pruned)) = candidate_shards(&plan, &snapshot, &shards, &mut meter)
        else {
            return Err(no_progress(meter.finish(), 0));
        };
        let tally = Tally {
            exact: plan.exact_sets(),
            plan: &plan,
            shards: &selected,
            max_file_bytes: request.max_file_bytes,
            walk: Walk::new(work(&selected, request.after), false),
            room: entry_room(unsearched_bytes(plan.query().unsearched_texts())),
        };
        let done = tally.walk.run(
            workers,
            request.scope.tenant_id(),
            Own::default(),
            &mut meter,
            |item, own, items, meter| Ok(tally.item(item, items, meter, own)),
        )?;
        let mut step = TallyStep {
            files: 0,
            repositories: BTreeMap::new(),
            languages: BTreeMap::new(),
            next: None,
            execution: ExecutionSummary::default(),
            shards_pruned: pruned,
            unsearched_texts: plan.query().unsearched_texts().to_vec(),
        };
        let merged = tally.merge(done, &mut step);
        if merged.skipped {
            meter.summary_mut().mark(PartialReason::FilePolicySkip);
        }
        if let Some(reasons) = merged.stop {
            for reason in reasons {
                meter.summary_mut().mark(reason);
            }
            // A stop must continue strictly after the request's position.
            let Some(progress) = merged.progress else {
                return Err(no_progress(meter.finish(), pruned));
            };
            step.next = Some(progress);
        }
        step.execution = meter.finish();
        Ok(step)
    }
}

/// The shards to prepare, as an index among the `shards` and the ordinal each starts at, in
/// position order: those after `after`, and its own shard from the ordinal after it unless it is
/// the shard's end.
fn work(shards: &[&LoadedShard], after: Option<FilePosition>) -> Vec<(usize, u32)> {
    shards
        .iter()
        .enumerate()
        .filter_map(|(s, shard)| Some((s, walk::start(shard, after)?)))
        .collect()
}

/// The work on one shard.
struct ShardTally {
    end: End,
    /// The last candidate dealt with.
    last: Option<u32>,
    /// The stop's reasons: cancellation, the deadline, the work limit or the response size.
    reasons: Vec<PartialReason>,
    /// The evaluation of a candidate dealt with skipped a file over `max_file_bytes`.
    skip: bool,
    /// The files counted.
    files: u64,
    /// The files counted per entry of the shard's language table, for the entries with one.
    languages: Vec<(u16, u64)>,
}

/// The entries one thread created in the shards it took, which ascend: the result of a step
/// holds at least these, so they bound its response bytes from below.
#[derive(Clone, Default)]
struct Own<'a> {
    repository: Option<RepositoryId>,
    languages: BTreeSet<&'a str>,
    bytes: usize,
}

/// What the merge of the walk's shards found.
struct Merged {
    /// The furthest position up to which every candidate is dealt with.
    progress: Option<FilePosition>,
    /// The reasons of the stop that ended the contiguously complete part, if one did.
    stop: Option<Vec<PartialReason>>,
    /// A merged shard skipped a file over `max_file_bytes`.
    skipped: bool,
}

/// One step's walk and what it counts with.
struct Tally<'a> {
    /// The query's candidate sets are exact: the tree is true for every candidate.
    exact: bool,
    plan: &'a QueryPlan,
    /// The selected shards in position order.
    shards: &'a [&'a LoadedShard],
    max_file_bytes: usize,
    walk: Walk,
    /// The response bytes the step's entries may take.
    room: usize,
}

impl<'a> Tally<'a> {
    /// Prepares the item's shard and counts its candidates from its start ordinal. Reports the
    /// shard's size to the fan-out once the step has progressed.
    fn item(
        &self,
        item: usize,
        items: &mut dyn Items,
        meter: &mut WorkMeter,
        own: &mut Own<'a>,
    ) -> ShardTally {
        let shard = self.shards[self.walk.work[item].0];
        let mut done = ShardTally {
            end: End::Stopped,
            last: None,
            reasons: Vec::new(),
            skip: false,
            files: 0,
            languages: Vec::new(),
        };
        let mut counts = vec![0u64; usize::from(shard.reader.language_count())];
        self.count(item, &mut done, &mut counts, items, meter, own);
        done.languages = counts
            .into_iter()
            .enumerate()
            .filter(|(_, n)| *n > 0)
            .map(|(id, n)| (id as u16, n))
            .collect();
        done
    }

    /// The candidates of a shard, the number of them whose content a check may read, and the
    /// shard context their check evaluates in; `None` when the work stopped. An exact set is
    /// counted without a check, so none of its candidates is read.
    fn prepare(
        &self,
        shard: &'a LoadedShard,
        meter: &mut WorkMeter,
    ) -> Option<(Candidates, u32, ShardContext<'a>)> {
        let mut context = self.plan.shard_context(&shard.reader);
        let candidates = self.plan.candidates(&mut context, meter)?.files;
        let read = if self.exact { 0 } else { candidates.len() };
        Some((candidates, read, context))
    }

    /// Deals with the candidates of `done`'s shard from its start ordinal, counting the matched
    /// files in `done` and per language table entry in `counts`. A candidate of an exact set is
    /// a matched file without a check.
    fn count(
        &self,
        item: usize,
        done: &mut ShardTally,
        counts: &mut [u64],
        items: &mut dyn Items,
        meter: &mut WorkMeter,
        own: &mut Own<'a>,
    ) {
        let (s, start) = self.walk.work[item];
        let shard = self.shards[s];
        let repository_id = shard_position(shard).0;
        meter.summary_mut().artifacts_examined += 1;
        let spent = meter.summary().work_units;
        let Some((candidates, read, mut context)) = self.prepare(shard, meter) else {
            return self.stopped(done, key(s, start), meter);
        };
        let preparation = meter.summary().work_units.saturating_sub(spent);
        let size = || fan_out_size(shard, read, preparation);
        let mut report = self.walk.report(&size, items, meter);
        for ordinal in candidates.iter_range(start..candidates.universe()) {
            let at = key(s, ordinal);
            if at >= self.walk.limit() {
                done.end = End::Cut;
                return;
            }
            let (matched, skipped) = if self.exact {
                // Its count unit pays for the read of its record.
                if !meter.spend(TALLY_FILE_UNITS) {
                    return self.stopped(done, at, meter);
                }
                (true, false)
            } else {
                if !meter.spend(1) {
                    return self.stopped(done, at, meter);
                }
                let matched = self
                    .plan
                    .file_evaluator(&mut context, ordinal, self.max_file_bytes, false)
                    .evaluate(meter);
                // A skip counts once the candidate is dealt with; the step that deals with a
                // candidate whose evaluation or count stops reports it.
                let skipped = take_skip(meter);
                let Some(matched) = matched else {
                    return self.stopped(done, at, meter);
                };
                (matched, skipped)
            };
            if matched {
                let file = shard.reader.file(ordinal);
                let id = file.language_id();
                let mut units = if self.exact { 0 } else { TALLY_FILE_UNITS };
                let mut bytes = 0;
                if done.files == 0 {
                    units += TALLY_ENTRY_UNITS;
                    if own.repository != Some(repository_id) {
                        bytes += TALLY_ENTRY_BYTES;
                    }
                }
                let label = (counts[usize::from(id)] == 0).then(|| shard.reader.language_label(id));
                if let Some(label) = label {
                    units += TALLY_ENTRY_UNITS + label.len() as u64;
                    if !own.languages.contains(label) {
                        bytes += TALLY_ENTRY_BYTES + label.len();
                    }
                }
                // The step's result would not fit the response: it ends before this shard.
                if own.bytes + bytes > self.room {
                    self.walk.cut(key(s, 0));
                    done.last = None;
                    done.skip = false;
                    done.files = 0;
                    counts.fill(0);
                    done.reasons = vec![PartialReason::OutputTruncated];
                    return;
                }
                if units > 0 && !meter.spend(units) {
                    return self.stopped(done, at, meter);
                }
                own.bytes += bytes;
                own.repository = Some(repository_id);
                if let Some(label) = label {
                    own.languages.insert(label);
                }
                done.files += 1;
                counts[usize::from(id)] += 1;
            }
            done.skip |= skipped;
            done.last = Some(ordinal);
            report.progressed(items, meter);
        }
        done.end = End::Complete;
        report.progressed(items, meter);
    }

    /// Ends a shard's work, stopped at the candidate with key `at`: nothing at or after it is
    /// dealt with.
    fn stopped(&self, done: &mut ShardTally, at: u64, meter: &mut WorkMeter) {
        done.reasons = self.walk.stop(at, meter);
    }

    /// Adds the shards' counts to `step` in position order up to the furthest point at which the
    /// walk is contiguously complete: every earlier shard done, and inside the first unfinished
    /// one the last candidate its thread dealt with. A shard whose entries would take the
    /// result over the response size is not added and stops the step before it.
    fn merge(&self, mut done: Vec<Option<ShardTally>>, step: &mut TallyStep) -> Merged {
        let mut merged = Merged {
            progress: None,
            stop: None,
            skipped: false,
        };
        let mut bytes = 0;
        for (item, &(s, _)) in self.walk.work.iter().enumerate() {
            let shard = self.shards[s];
            let (repository_id, partition) = shard_position(shard);
            let position = |file_ordinal| FilePosition {
                repository_id,
                partition,
                file_ordinal,
            };
            // A shard no thread dealt with lies after a stop in an earlier one.
            let Some(done) = done[item].take() else {
                debug_assert!(false, "a shard after the walk's stop");
                merged.stop = Some(Vec::new());
                break;
            };
            let mut added = 0;
            if done.files > 0 && !step.repositories.contains_key(&repository_id) {
                added += TALLY_ENTRY_BYTES;
            }
            for &(id, _) in &done.languages {
                let label = shard.reader.language_label(id);
                if !step.languages.contains_key(label) {
                    added += TALLY_ENTRY_BYTES + label.len();
                }
            }
            if bytes + added > self.room {
                merged.stop = Some(vec![PartialReason::OutputTruncated]);
                break;
            }
            bytes += added;
            if done.files > 0 {
                step.files += done.files;
                *step.repositories.entry(repository_id).or_default() += done.files;
            }
            for (id, files) in done.languages {
                let label = shard.reader.language_label(id);
                match step.languages.get_mut(label) {
                    Some(n) => *n += files,
                    None => {
                        step.languages.insert(label.to_owned(), files);
                    }
                }
            }
            // A thread records a skip only at a candidate it dealt with.
            merged.skipped |= done.skip;
            if let Some(last) = done.last {
                merged.progress = Some(position(last));
            }
            if done.end != End::Complete {
                // A cut lies after a stop in an earlier shard.
                debug_assert_eq!(done.end, End::Stopped);
                merged.stop = Some(done.reasons);
                break;
            }
            merged.progress = Some(position(u32::MAX));
        }
        merged
    }
}
