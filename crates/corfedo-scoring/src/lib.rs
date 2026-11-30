//! Pure structural signal scoring and lexicographic rank ordering.
mod saturation;
mod scorer;
mod signals;
mod traits;
pub use saturation::*;
pub use scorer::*;
use serde::{Deserialize, Serialize};
pub use signals::*;
pub use traits::*;
/// Smaller keys rank first. Identity breaks ties without changing relevance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StableRank<I> {
    pub relevance: i64,
    pub identity: I,
}

impl<I: Ord> Ord for StableRank<I> {
    fn cmp(&self, rhs: &Self) -> std::cmp::Ordering {
        rhs.relevance
            .cmp(&self.relevance)
            .then(self.identity.cmp(&rhs.identity))
    }
}

impl<I: Ord> PartialOrd for StableRank<I> {
    fn partial_cmp(&self, rhs: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(rhs))
    }
}

pub fn quantize(score: f32) -> i64 {
    if score.is_finite() {
        (score.max(0.0) as f64 * 1000.0)
            .round()
            .min(i64::MAX as f64) as i64
    } else {
        0
    }
}
