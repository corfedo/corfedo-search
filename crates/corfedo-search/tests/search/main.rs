//! The reference evaluator of search and tally on small fixtures with hand-computed expectations,
//! and the engine's token lookups, score functions, planner, search (its file, file-name and
//! repository results and the content match of its hits) and tally compared with it.

#[path = "../common/mod.rs"]
mod common;
#[cfg(feature = "allocation-profile")]
#[path = "../../src/measurements.rs"]
pub mod measurements;
#[allow(dead_code)]
#[path = "../../src/plan/mod.rs"]
mod plan;
use common::reference;
#[allow(dead_code, unused_imports)]
#[path = "../../src/superindex/mod.rs"]
mod superindex;
pub use corfedo_search::{PermitSource, SearchError, content};

mod support;

mod cases;
mod engine;
mod evaluator;
mod files;
mod inputs;
mod module_steps;
mod planner;
mod render;
mod repositories;
mod rounds;
mod tally;
mod workers;
