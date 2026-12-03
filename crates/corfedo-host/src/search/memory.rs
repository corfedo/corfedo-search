//! Load charges, admitted before a load starts: what the load retains, as its artifacts declare,
//! and the envelope of transient memory around it. Control admits placements with the same
//! values (`EngineLimits`).
use super::Task;
use corfedo_shard::SHARD_LOAD_BYTES;

/// What the load retains once installed: the shard's declared bytes, which for a partition 0
/// include its build's module share.
pub(super) fn resident(task: &Task) -> u64 {
    task.references[0].resident_bytes()
}

/// The load's charge: what it retains and the transient memory around it. A load whose charge
/// would grow beyond it fails with `load-memory-estimate`.
pub(super) fn peak(task: &Task) -> u64 {
    resident(task).saturating_add(SHARD_LOAD_BYTES)
}
