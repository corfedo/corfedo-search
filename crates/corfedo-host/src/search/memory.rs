//! Load charges, admitted before a load starts: what the load retains, as its artifacts declare,
//! and the envelope of transient memory around it. Control admits placements with the same
//! values (`EngineLimits`).
use super::{Key, Task};
use corfedo_shard::SHARD_LOAD_BYTES;

/// What the load retains once installed: a shard's declared bytes. A module index is retained
/// within its partition 0s' declared bytes and the base slack it keeps from its rebuild's
/// envelope.
pub(super) fn resident(task: &Task) -> u64 {
    match task.key {
        Key::Shard(_) => task.references[0].resident_bytes(),
        Key::Modules(_) => 0,
    }
}

/// The transient memory around a load; a module index rebuild's
/// [`corfedo_discovery::index::module_index_envelope`] for the inputs it starts from.
pub(super) fn envelope(task: &Task) -> u64 {
    match task.key {
        Key::Shard(_) => SHARD_LOAD_BYTES,
        Key::Modules(_) => task.modules.as_ref().map_or(0, |m| m.envelope),
    }
}

/// The load's charge: what it retains and its envelope. A load whose charge would grow beyond it
/// fails with `load-memory-estimate`.
pub(super) fn peak(task: &Task) -> u64 {
    resident(task).saturating_add(envelope(task))
}
