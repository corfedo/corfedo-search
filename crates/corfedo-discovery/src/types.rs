use corfedo_model::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleKey {
    pub repository_id: RepositoryId,
    pub directory: String,
}

/// The module ranking of a search step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleRanking {
    /// The first modules in rank order, complete.
    Ranked(Vec<ModuleKey>),
    /// The meter stopped the ranking before it finished; no modules are ranked.
    Stopped,
}

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("module index exceeds its configured byte budget")]
    IndexLimit,
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("invalid module records")]
    Artifact,
    #[error("module index build cancelled")]
    Cancelled,
    #[error("module index: {0}")]
    Index(#[from] tantivy::TantivyError),
}
