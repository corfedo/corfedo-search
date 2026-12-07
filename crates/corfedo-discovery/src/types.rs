use corfedo_model::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleKey {
    pub repository_id: RepositoryId,
    pub directory: String,
}

/// The module ranking of a search step.
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleRanking {
    /// The first modules in rank order with their scores, complete.
    Ranked(Vec<crate::RankedModule>),
    /// The meter stopped the ranking before it finished; no modules are ranked.
    Stopped,
}

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("invalid module index")]
    Artifact,
    /// The partition 0 of a pinned build is not loaded in the module index.
    #[error("pinned builds are not loaded in the module index")]
    MissingBuilds,
}
