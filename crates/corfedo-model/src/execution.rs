//! Request-wide cooperative work, deadline and cancellation accounting.
use crate::ModelError;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionBudget {
    pub deadline_ms: u32,
    pub max_work_units: u64,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            deadline_ms: 5000,
            max_work_units: 256 * 1024 * 1024,
        }
    }
}

impl ExecutionBudget {
    pub fn validate(self) -> Result<(), ModelError> {
        if self.deadline_ms == 0
            || self.deadline_ms > 60_000
            || self.max_work_units == 0
            || self.max_work_units > 4 * 1024 * 1024 * 1024
        {
            return Err(ModelError("execution budget"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct WorkCancellation(Arc<AtomicBool>, Option<Instant>);
impl WorkCancellation {
    /// Carries the original admission deadline into every downstream work meter.
    pub fn until(deadline: Instant) -> Self {
        Self(Arc::default(), Some(deadline))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PartialReason {
    Deadline,
    WorkLimit,
    UnavailableArtifact,
    Cancelled,
    FilePolicySkip,
    OutputTruncated,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutionSummary {
    pub work_units: u64,
    pub artifacts_examined: u64,
    pub partial_reasons: Vec<PartialReason>,
    pub retained_results: usize,
}

impl ExecutionSummary {
    pub fn complete(&self) -> bool {
        self.partial_reasons.is_empty()
    }

    pub fn mark(&mut self, reason: PartialReason) {
        if !self.partial_reasons.contains(&reason) {
            self.partial_reasons.push(reason);
        }
    }
}

/// Units and calls after which `spend` reads the deadline clock. A reservation of at
/// least `CLOCK_CHECK_UNITS` reads it before its operation and again at the next call,
/// so the deadline is detected within one such window of unmetered work.
const CLOCK_CHECK_UNITS: u64 = 1024;
const CLOCK_CHECK_CALLS: u32 = 64;
/// Units a forked meter draws from the shared pool at a time. Idle forks hold at most
/// this many unspent units each, so a shared limit is reached at most
/// `forks × POOL_CHUNK_UNITS` units early.
const POOL_CHUNK_UNITS: u64 = 4096;
/// A work unit accounts for one input byte, token comparison, posting, AST node or emitted record.
/// Reservations precede bounded operations; a failed reservation performs no operation. An
/// operation that ends before using its whole reservation may refund the unused part.
/// Cancellation and the work limit are checked on every call; the deadline clock is read
/// once per `CLOCK_CHECK_UNITS` units or `CLOCK_CHECK_CALLS` calls.
pub struct WorkMeter {
    limit: u64,
    deadline: Instant,
    cancellation: WorkCancellation,
    summary: ExecutionSummary,
    unchecked_units: u64,
    unchecked_calls: u32,
    expired: bool,
    /// Unreserved units shared with sibling forks; `limit` counts the units drawn and not
    /// returned by a refund, less the units held.
    pool: Option<Arc<AtomicU64>>,
    /// The spent total up to which `spend` ignores the deadline; see
    /// [`Self::release_to_complete`].
    completion: u64,
}

impl WorkMeter {
    pub fn new(
        budget: ExecutionBudget,
        cancellation: WorkCancellation,
    ) -> Result<Self, ModelError> {
        Self::with_deadline(
            budget,
            cancellation,
            Instant::now() + Duration::from_millis(budget.deadline_ms.into()),
        )
    }

    pub fn with_deadline(
        budget: ExecutionBudget,
        cancellation: WorkCancellation,
        deadline: Instant,
    ) -> Result<Self, ModelError> {
        budget.validate()?;
        let deadline = cancellation.1.map_or(deadline, |d| d.min(deadline));
        Ok(Self {
            limit: budget.max_work_units,
            deadline,
            cancellation,
            summary: ExecutionSummary::default(),
            // The first call reads the clock.
            unchecked_units: CLOCK_CHECK_UNITS,
            unchecked_calls: 0,
            expired: false,
            pool: None,
            completion: 0,
        })
    }

    /// Meters for `n` parallel workers that share this meter's remaining units, deadline
    /// and cancellation. Merge them back with [`Self::join`] before spending again.
    /// Forks of a fork draw from the same shared pool as their siblings, so workers that
    /// join a running query can be forked from any running worker and joined into the
    /// original meter.
    pub fn fork(&self, n: usize) -> Vec<Self> {
        let pool = self
            .pool
            .clone()
            .unwrap_or_else(|| Arc::new(AtomicU64::new(self.limit - self.summary.work_units)));
        (0..n)
            .map(|_| Self {
                limit: 0,
                deadline: self.deadline,
                cancellation: self.cancellation.clone(),
                summary: ExecutionSummary::default(),
                unchecked_units: CLOCK_CHECK_UNITS,
                unchecked_calls: 0,
                expired: self.expired,
                pool: Some(pool.clone()),
                completion: 0,
            })
            .collect()
    }

    /// Adds the forks' spent units, examined artifacts, retained results and partial reasons.
    /// A fork that forks are joined into is not spent from again: its limit counts only the
    /// units it drew itself.
    pub fn join(&mut self, forks: impl IntoIterator<Item = Self>) {
        for fork in forks {
            self.summary.work_units += fork.summary.work_units;
            self.summary.artifacts_examined += fork.summary.artifacts_examined;
            self.summary.retained_results += fork.summary.retained_results;
            for reason in fork.summary.partial_reasons {
                self.summary.mark(reason);
            }
            self.expired |= fork.expired;
        }
    }

    /// Draws at least `needed` more units from the shared pool.
    fn draw(&mut self, needed: u64) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        let mut drawn = 0;
        let taken = pool.fetch_update(Ordering::AcqRel, Ordering::Acquire, |available| {
            drawn = needed.max(POOL_CHUNK_UNITS).min(available);
            (drawn >= needed).then(|| available - drawn)
        });
        if taken.is_ok() {
            self.limit += drawn;
        }
        taken.is_ok()
    }

    pub fn spend(&mut self, units: u64) -> bool {
        if self.cancellation.is_cancelled() {
            self.summary.mark(PartialReason::Cancelled);
            return false;
        }
        self.unchecked_calls += 1;
        if !self.expired
            && (self.unchecked_units >= CLOCK_CHECK_UNITS
                || units >= CLOCK_CHECK_UNITS
                || self.unchecked_calls >= CLOCK_CHECK_CALLS)
        {
            self.unchecked_units = 0;
            self.unchecked_calls = 0;
            self.expired = Instant::now() >= self.deadline;
        }
        if self.expired {
            self.summary.mark(PartialReason::Deadline);
            if !self.completes(units) {
                return false;
            }
        }
        let available = self.limit - self.summary.work_units;
        if units > available && !self.draw(units - available) {
            self.summary.mark(PartialReason::WorkLimit);
            return false;
        }
        self.summary.work_units += units;
        self.unchecked_units += units;
        true
    }

    /// Returns `units` that the caller declares an ended operation did not use: they leave the
    /// spent total and can be spent again. The meter does not check the declaration; it returns
    /// at most the units it has spent. A fork returns refunded units to the shared pool beyond
    /// `POOL_CHUNK_UNITS` unspent units, and keeps units it drew or had released. The deadline
    /// clock still counts the refunded units, and a refund checks neither cancellation nor the
    /// deadline.
    pub fn refund(&mut self, units: u64) {
        debug_assert!(
            units <= self.summary.work_units,
            "refund exceeds spent units"
        );
        let units = units.min(self.summary.work_units);
        self.summary.work_units -= units;
        if let Some(pool) = &self.pool {
            let excess =
                units.min((self.limit - self.summary.work_units).saturating_sub(POOL_CHUNK_UNITS));
            if excess > 0 {
                self.limit -= excess;
                pool.fetch_add(excess, Ordering::AcqRel);
            }
        }
    }

    /// Holds `units` back from `spend` and from later forks until [`Self::release`] returns
    /// them, so work that must follow keeps its budget. Fails, marking `WorkLimit`, when fewer
    /// units remain.
    pub fn hold(&mut self, units: u64) -> bool {
        let available = self.limit - self.summary.work_units;
        if units > available && !self.draw(units - available) {
            self.summary.mark(PartialReason::WorkLimit);
            return false;
        }
        self.limit -= units;
        true
    }

    /// Returns units held by [`Self::hold`].
    pub fn release(&mut self, units: u64) {
        self.limit += units;
    }

    /// Returns units held by [`Self::hold`] for the work that completes a result the work so far
    /// has decided, such as writing the hits a page keeps: `spend` takes the next `units` units
    /// even after the deadline, which it still marks. Cancellation and the work limit apply.
    pub fn release_to_complete(&mut self, units: u64) {
        self.release(units);
        self.completion = self.summary.work_units + units;
    }

    /// Whether units released to complete a result remain and `units` stays within them.
    fn completes(&self, units: u64) -> bool {
        self.summary.work_units < self.completion
            && self.summary.work_units + units <= self.completion
    }

    /// Units this meter may still spend, including the shared pool of a fork.
    pub fn remaining(&self) -> u64 {
        self.limit - self.summary.work_units
            + self.pool.as_ref().map_or(0, |p| p.load(Ordering::Acquire))
    }

    pub fn summary(&self) -> &ExecutionSummary {
        &self.summary
    }

    pub fn summary_mut(&mut self) -> &mut ExecutionSummary {
        &mut self.summary
    }

    pub fn finish(self) -> ExecutionSummary {
        self.summary
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStatus {
    Found,
    NotFound,
    StalePin,
    Unavailable,
    OutOfScope,
    InvalidReference,
}
