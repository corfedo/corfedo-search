//! Process-local admission accounting. Charges follow allocation owners, not requests.
use crate::WorkCancellation;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum MemoryClass {
    Loading,
    Reader,
    Superindex,
    /// Module index segments and the slack of the module shares beyond them.
    Modules,
    Building,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUsage {
    pub capacity: u64,
    pub used: u64,
    pub peak: u64,
    pub waiting: usize,
    /// Loading, reader, superindex, module index and building charges, respectively.
    pub classes: [u64; 5],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MemoryError {
    #[error("operation exceeds memory capacity")]
    Capacity,
    #[error("memory is occupied by other owners")]
    Busy,
    #[error("memory reservation is smaller than prepared data")]
    Underestimated,
    #[error("memory representation is not accounted")]
    Unaccounted,
    #[error("memory wait cancelled")]
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct MemoryBudget(Arc<(Mutex<BudgetState>, Condvar)>);
#[derive(Debug)]
struct BudgetState {
    usage: MemoryUsage,
    waiters: VecDeque<Arc<()>>,
    mapped: u64,
}

impl MemoryBudget {
    pub fn new(capacity: u64) -> Self {
        Self(Arc::new((
            Mutex::new(BudgetState {
                usage: MemoryUsage {
                    capacity,
                    used: 0,
                    peak: 0,
                    waiting: 0,
                    classes: [0; 5],
                },
                waiters: VecDeque::new(),
                mapped: 0,
            }),
            Condvar::new(),
        )))
    }

    pub fn usage(&self) -> MemoryUsage {
        let state = self.0.0.lock().expect("memory budget");
        MemoryUsage {
            waiting: state.waiters.len(),
            ..state.usage
        }
    }

    /// Mapped file bytes are reported separately from managed heap admission.
    pub fn mapped_bytes(&self) -> u64 {
        self.0.0.lock().expect("memory budget").mapped
    }

    pub fn reserve(&self, bytes: u64, class: MemoryClass) -> Result<MemoryCharge, MemoryError> {
        self.reserve_within(bytes, class, u64::MAX)
    }

    /// Reserves `bytes` only while the budget's charges stay within `limit` (and the capacity):
    /// `Capacity` when `bytes` alone exceed it, `Busy` when other charges leave no room.
    pub fn reserve_within(
        &self,
        bytes: u64,
        class: MemoryClass,
        limit: u64,
    ) -> Result<MemoryCharge, MemoryError> {
        let mut state = self.0.0.lock().expect("memory budget");
        let limit = limit.min(state.usage.capacity);
        if bytes > limit {
            return Err(MemoryError::Capacity);
        }
        if !state.waiters.is_empty() || bytes > limit.saturating_sub(state.usage.used) {
            return Err(MemoryError::Busy);
        }
        Ok(self.charge(&mut state.usage, bytes, class))
    }

    fn charge(&self, usage: &mut MemoryUsage, bytes: u64, class: MemoryClass) -> MemoryCharge {
        usage.used += bytes;
        usage.peak = usage.peak.max(usage.used);
        usage.classes[class as usize] += bytes;
        MemoryCharge {
            budget: self.clone(),
            bytes,
            class,
        }
    }

    /// FIFO blocking admission. Cancellation is checked at most 50 ms after a quiet wait.
    /// Call from blocking work; hold no partial build reservations while waiting.
    pub fn wait_reserve(
        &self,
        bytes: u64,
        class: MemoryClass,
        cancel: &WorkCancellation,
    ) -> Result<MemoryCharge, MemoryError> {
        let mut state = self.0.0.lock().expect("memory budget");
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        if bytes > state.usage.capacity {
            return Err(MemoryError::Capacity);
        }
        let ticket = Arc::new(());
        state.waiters.push_back(ticket.clone());
        loop {
            if cancel.is_cancelled() {
                state.waiters.retain(|other| !Arc::ptr_eq(other, &ticket));
                self.0.1.notify_all();
                return Err(MemoryError::Cancelled);
            }
            if state
                .waiters
                .front()
                .is_some_and(|first| Arc::ptr_eq(first, &ticket))
                && bytes <= state.usage.capacity - state.usage.used
            {
                state.waiters.pop_front();
                let charge = self.charge(&mut state.usage, bytes, class);
                self.0.1.notify_all();
                return Ok(charge);
            }
            state = self
                .0
                .1
                .wait_timeout(state, Duration::from_millis(50))
                .expect("memory budget")
                .0;
        }
    }
}

/// Non-cloneable allocation charge. Use Arc around an owner when sharing its data.
/// Store the charge after the owned data so Rust drops the allocations first.
#[derive(Debug)]
pub struct MemoryCharge {
    budget: MemoryBudget,
    bytes: u64,
    class: MemoryClass,
}

impl MemoryCharge {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Transfers existing capacity without temporarily releasing or acquiring bytes.
    pub fn split(&mut self, bytes: u64, class: MemoryClass) -> Result<Self, MemoryError> {
        if bytes > self.bytes {
            return Err(MemoryError::Underestimated);
        }
        let mut state = self.budget.0.0.lock().expect("memory budget");
        let usage = &mut state.usage;
        usage.classes[self.class as usize] -= bytes;
        usage.classes[class as usize] += bytes;
        self.bytes -= bytes;
        Ok(Self {
            budget: self.budget.clone(),
            bytes,
            class,
        })
    }

    /// Whether `other` belongs to the same budget.
    pub fn same_budget(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.budget.0, &other.budget.0)
    }

    /// Moves `other`'s bytes into this charge, in this charge's class; the budget's use does not
    /// change. Both charges must belong to the same budget.
    pub fn absorb(&mut self, mut other: MemoryCharge) -> Result<(), MemoryError> {
        if !self.same_budget(&other) {
            return Err(MemoryError::Unaccounted);
        }
        let mut state = self.budget.0.0.lock().expect("memory budget");
        let usage = &mut state.usage;
        usage.classes[other.class as usize] -= other.bytes;
        usage.classes[self.class as usize] += other.bytes;
        self.bytes += other.bytes;
        other.bytes = 0;
        Ok(())
    }

    pub fn track_mapped(&self, bytes: u64) -> MappedCharge {
        self.budget.0.0.lock().expect("memory budget").mapped += bytes;
        MappedCharge {
            budget: self.budget.clone(),
            bytes,
        }
    }

    /// Adds `bytes` to this charge with the admission of [`MemoryBudget::reserve`]: `Capacity`
    /// when the grown charge cannot fit the budget, `Busy` when other owners hold the memory.
    pub fn grow(&mut self, bytes: u64) -> Result<(), MemoryError> {
        let mut state = self.budget.0.0.lock().expect("memory budget");
        if self.bytes.saturating_add(bytes) > state.usage.capacity {
            return Err(MemoryError::Capacity);
        }
        if !state.waiters.is_empty() || bytes > state.usage.capacity - state.usage.used {
            return Err(MemoryError::Busy);
        }
        let usage = &mut state.usage;
        usage.used += bytes;
        usage.peak = usage.peak.max(usage.used);
        usage.classes[self.class as usize] += bytes;
        self.bytes += bytes;
        Ok(())
    }

    pub fn shrink(&mut self, bytes: u64) -> Result<(), MemoryError> {
        if bytes > self.bytes {
            return Err(MemoryError::Underestimated);
        }
        let released = self.bytes - bytes;
        let mut state = self.budget.0.0.lock().expect("memory budget");
        let usage = &mut state.usage;
        usage.used -= released;
        usage.classes[self.class as usize] -= released;
        self.bytes = bytes;
        self.budget.0.1.notify_all();
        Ok(())
    }
}

impl Drop for MemoryCharge {
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        let mut state = self.budget.0.0.lock().expect("memory budget");
        let usage = &mut state.usage;
        usage.used -= self.bytes;
        usage.classes[self.class as usize] -= self.bytes;
        self.budget.0.1.notify_all();
    }
}

/// Reports a mapping for as long as its reader owns it; it consumes no heap budget.
#[derive(Debug)]
pub struct MappedCharge {
    budget: MemoryBudget,
    bytes: u64,
}

impl Drop for MappedCharge {
    fn drop(&mut self) {
        self.budget.0.0.lock().expect("memory budget").mapped -= self.bytes;
    }
}
