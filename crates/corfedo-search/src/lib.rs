//! Coherent immutable search snapshots, bounded query execution and pinned content reads.
pub mod chunks;
pub mod content;
mod engine;
#[cfg(feature = "allocation-profile")]
pub mod measurements;
pub mod order;
pub mod plan;
pub mod registry;
pub mod score;
pub mod superindex;
mod types;
mod workers;
pub use engine::*;
pub use types::*;
pub use workers::{PermitSource, WorkerLimits, WorkerPool};

pub use corfedo_model::WorkCancellation as Cancellation;
