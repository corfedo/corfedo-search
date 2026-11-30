//! The ordered shard walk of the tally: selected shards in position order, each prepared once and
//! its candidates dealt with by ascending ordinal from a start ordinal.
//! The calling thread takes the shards in that order; once the step has progressed past its
//! position, extra workers from a [`WorkerPool`] take the following ones. A stop or cut at a
//! candidate's key ends the walk there: no thread takes a shard or deals with a candidate at or
//! after it.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Converts the work units spent preparing a shard's candidates (the posting intersection and
/// candidate setup) to scanned-byte equivalents in the size the shard reports to the fan-out.
const PREPARATION_BYTES_PER_UNIT: u64 = 64;

/// How the work on an item ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum End {
    /// Every candidate was dealt with.
    Complete,
    /// The remaining candidates lie at or after the walk's limit.
    Cut,
    /// The budget, the deadline, cancellation or the response size stopped the work.
    Stopped,
}

/// Removes the stop reasons a thread's meter marked: their work is reported at the merge.
pub(super) fn take_stop_reasons(meter: &mut WorkMeter) -> Vec<PartialReason> {
    let reasons = &mut meter.summary_mut().partial_reasons;
    let stops = [
        PartialReason::Cancelled,
        PartialReason::Deadline,
        PartialReason::WorkLimit,
    ];
    let taken = reasons
        .iter()
        .copied()
        .filter(|r| stops.contains(r))
        .collect();
    reasons.retain(|r| !stops.contains(r));
    taken
}

/// Removes a file-policy skip a thread's meter marked; true when there was one.
pub(super) fn take_skip(meter: &mut WorkMeter) -> bool {
    let reasons = &mut meter.summary_mut().partial_reasons;
    let skipped = reasons.contains(&PartialReason::FilePolicySkip);
    reasons.retain(|r| *r != PartialReason::FilePolicySkip);
    skipped
}

/// The order of a candidate within a walk: its shard's index among the selected shards, then its
/// ordinal.
pub(super) fn key(shard: usize, ordinal: u32) -> u64 {
    (shard as u64) << 32 | u64::from(ordinal)
}

/// The size a prepared shard reports to the fan-out: its estimated candidate bytes plus its
/// preparation work in scanned-byte equivalents.
pub(super) fn fan_out_size(shard: &LoadedShard, candidates: u32, preparation_units: u64) -> u64 {
    let (files, _, source) = shard.reader.numeric_totals();
    (u64::from(candidates).saturating_mul(source) / files.max(1))
        .saturating_add(PREPARATION_BYTES_PER_UNIT.saturating_mul(preparation_units))
}

/// The ordinal a walk continuing strictly after `after` starts `shard` at: 0 for a shard after
/// it, the ordinal after it in its own shard; `None` for a shard before it, and for its own shard
/// when it is the shard's end.
pub(super) fn start(shard: &LoadedShard, after: Option<FilePosition>) -> Option<u32> {
    let Some(after) = after else {
        return Some(0);
    };
    let (repository_id, partition) = shard_position(shard);
    match (repository_id, partition).cmp(&(after.repository_id, after.partition)) {
        std::cmp::Ordering::Less => None,
        std::cmp::Ordering::Equal if after.file_ordinal == u32::MAX => None,
        std::cmp::Ordering::Equal => Some(after.file_ordinal + 1),
        std::cmp::Ordering::Greater => Some(0),
    }
}

/// One ordered walk over prepared shards, which the threads dealing with its items share.
pub(super) struct Walk {
    /// The shards to prepare, as an index among the selected shards and the ordinal to start
    /// at, in position order.
    pub(super) work: Vec<(usize, u32)>,
    /// Candidates at or after this key are not dealt with: they lie after a stop or a cut.
    limit: AtomicU64,
    /// The step has progressed past the request's position.
    progressed: AtomicBool,
}

impl Walk {
    pub(super) fn new(work: Vec<(usize, u32)>, progressed: bool) -> Self {
        Self {
            work,
            limit: AtomicU64::new(u64::MAX),
            progressed: AtomicBool::new(progressed),
        }
    }

    pub(super) fn limit(&self) -> u64 {
        self.limit.load(Ordering::Acquire)
    }

    /// Nothing at or after `key` is dealt with.
    pub(super) fn cut(&self, key: u64) {
        self.limit.fetch_min(key, Ordering::AcqRel);
    }

    /// Stops the walk at the candidate with key `at` and returns the stop's reasons.
    pub(super) fn stop(&self, at: u64, meter: &mut WorkMeter) -> Vec<PartialReason> {
        self.cut(at);
        take_stop_reasons(meter)
    }

    /// Deals with the walk's items on the calling thread and on the extra workers the pool
    /// grants. Each thread starts from its own copy of `state` and takes items until none remain
    /// or the next starts at or after the limit; an error stops every thread. Returns the result
    /// of `item` per item, `None` for an item no thread dealt with.
    pub(super) fn run<S, T, F>(
        &self,
        workers: Option<&WorkerPool>,
        tenant: TenantId,
        state: S,
        meter: &mut WorkMeter,
        item: F,
    ) -> Result<Vec<Option<T>>, SearchError>
    where
        S: Clone + Sync,
        T: Send,
        F: Fn(usize, &mut S, &mut dyn Items, &mut WorkMeter) -> Result<T, SearchError> + Sync,
    {
        let thread = |items: &mut dyn Items, meter: &mut WorkMeter| {
            let mut state = state.clone();
            let mut done = Vec::new();
            while let Some(i) = items.next() {
                let (s, start) = self.work[i];
                if key(s, start) >= self.limit() {
                    break;
                }
                match item(i, &mut state, items, meter) {
                    Ok(result) => done.push((i, result)),
                    Err(error) => {
                        self.cut(0);
                        return Err(error);
                    }
                }
            }
            Ok(done)
        };
        let mut done: Vec<Option<T>> = (0..self.work.len()).map(|_| None).collect();
        for partial in crate::workers::scan(workers, tenant, self.work.len(), meter, thread) {
            for (i, result) in partial? {
                done[i] = Some(result);
            }
        }
        Ok(done)
    }

    /// Starts reporting a prepared shard of `size` to the fan-out: at once when the step has
    /// progressed, else once the thread has dealt with a candidate of it or finished it. Before
    /// the step has progressed, workers could spend the budget its first candidate needs.
    pub(super) fn report<'a>(
        &'a self,
        size: &'a dyn Fn() -> u64,
        items: &mut dyn Items,
        meter: &WorkMeter,
    ) -> Report<'a> {
        let unreported = !self.progressed.load(Ordering::Acquire);
        if !unreported {
            items.prepared(size, meter);
        }
        Report {
            walk: self,
            size,
            unreported,
        }
    }
}

/// The size report of one prepared shard.
pub(super) struct Report<'a> {
    walk: &'a Walk,
    size: &'a dyn Fn() -> u64,
    unreported: bool,
}

impl Report<'_> {
    /// Records that the thread has dealt with a candidate of the shard or finished it: the step
    /// has progressed, and the shard is reported if it has not been.
    pub(super) fn progressed(&mut self, items: &mut dyn Items, meter: &WorkMeter) {
        if self.unreported {
            self.unreported = false;
            self.walk.progressed.store(true, Ordering::Release);
            items.prepared(self.size, meter);
        }
    }
}
