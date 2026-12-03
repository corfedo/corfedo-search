//! What the segment merges of the engine's indexes share: the overlap pool a merge reserves its
//! scratch and new segments in ([`Overlap`], [`Held`]), why a merge or its commit is refused
//! ([`CompactionError`], [`Refusal`]), how a commit moves the charges of its inputs and new
//! segments ([`funding`], [`fund`]), and the threads a merge runs on ([`Workers`], [`run`]).
//! The merges themselves and each index's replacement of its inputs stay with the index.
mod funding;
mod overlap;
mod workers;

pub use funding::{Charged, Funding, Refusal, fund, funding, one_budget};
pub use overlap::{Held, Overlap};
pub use workers::{PermitSource, Queued, Workers, run};

use corfedo_model::MemoryError;

/// Why a compaction was not prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompactionError {
    /// The new segment would be larger than what its live shards or builds declare.
    #[error("merged segment exceeds what its shards or builds declare")]
    OverBound,
    /// The new segment would be larger than the segment cap.
    #[error("merged segment exceeds the segment cap")]
    OverCap,
    /// The merge scratch, the new segments and the inputs they replace would exceed the overlap
    /// pool's limit.
    #[error("compaction exceeds the overlap pool")]
    OverReserve,
    /// The merge was stopped before it finished ([`Workers::until`]).
    #[error("compaction stopped")]
    Stopped,
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

impl CompactionError {
    /// Whether the same work would be refused again: a stopped merge and memory other owners
    /// hold pass.
    pub fn refused(self) -> bool {
        !matches!(self, Self::Stopped | Self::Memory(MemoryError::Busy))
    }
}
