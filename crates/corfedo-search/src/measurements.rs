//! Per-operation corpus counters for the allocation-profile build.
use std::cell::Cell;
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct Counters {
    pub superindex_ns: u64,
    pub compaction_sizing_ns: u64,
    pub compaction_writing_ns: u64,
    pub shard_files_touched: u64,
    pub source_files_touched: u64,
    pub bytes_scanned: u64,
    pub symbols_verified: u64,
}
thread_local! {
    static COUNTERS:Cell<Counters>=Cell::new(Counters::default());
    static SOURCE:Cell<bool>=const{Cell::new(false)};
}

pub fn measure<T>(operation: impl FnOnce() -> T) -> (T, Counters) {
    let previous = COUNTERS.replace(Counters::default());
    let value = operation();
    let counters = COUNTERS.replace(previous);
    (value, counters)
}

pub(crate) fn update(f: impl FnOnce(&mut Counters)) {
    let mut counters = COUNTERS.get();
    f(&mut counters);
    COUNTERS.set(counters);
}

pub(crate) fn submitted(bytes: usize) {
    if SOURCE.get() {
        update(|c| c.bytes_scanned += bytes as u64);
    }
}

pub(crate) struct SourceGuard(bool);
impl SourceGuard {
    pub(crate) fn new() -> Self {
        Self(SOURCE.replace(true))
    }
}

impl Drop for SourceGuard {
    fn drop(&mut self) {
        SOURCE.set(self.0);
    }
}
