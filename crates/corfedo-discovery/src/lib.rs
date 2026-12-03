//! Per-tenant module indexes over the module indexes of builds' partition 0s: one-build segments
//! read from the shards, merged segments that compactions build, and the module ranking of a
//! search step.
mod compaction;
pub mod index;
mod ranking;
mod segment;
mod types;
pub use compaction::{CompactionError, Merged, Overlap, Refusal, Replacement, Workers};
pub use ranking::*;
pub use segment::{Segment, SegmentId};
pub use types::*;

pub use corfedo_model::WorkCancellation as Cancellation;
