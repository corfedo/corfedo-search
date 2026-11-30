use corfedo_protocol::engine as p;

/// Public diagnostics contain bounded categories, never storage URLs or parser input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LoadFailure {
    #[error("load exceeds local memory capacity")]
    MemoryCapacity,
    #[error("waiting for memory held by other owners")]
    MemoryBusy,
    #[error("load memory estimate exceeded")]
    MemoryEstimate,
    #[error("invalid artifact")]
    Artifact,
    #[error("artifact storage unavailable")]
    Storage,
    #[error("artifact publication rejected")]
    Publication,
    #[error("artifact preparation failed")]
    Internal,
    /// The node does not load the entry: the assignment entry itself is refused.
    #[error("{0}")]
    Refused(super::refusal::AssignmentRefusal),
}

impl LoadFailure {
    pub fn classify(error: &anyhow::Error) -> Self {
        if let Some(e) = error.downcast_ref::<corfedo_model::MemoryError>() {
            return match e {
                corfedo_model::MemoryError::Busy => Self::MemoryBusy,
                corfedo_model::MemoryError::Capacity => Self::MemoryCapacity,
                _ => Self::MemoryEstimate,
            };
        }
        use corfedo_storage::StorageError;
        if let Some(e) = error.downcast_ref::<StorageError>() {
            return match e {
                StorageError::Invalid(_) | StorageError::Conflict => Self::Artifact,
                _ => Self::Storage,
            };
        }
        if error.downcast_ref::<std::io::Error>().is_some() {
            return Self::Storage;
        }
        if let Some(e) = error.downcast_ref::<corfedo_discovery::DiscoveryError>() {
            use corfedo_discovery::DiscoveryError as E;
            // Only module records that fail validation are at fault; every other error is the
            // node's and retryable.
            return match e {
                E::Artifact | E::Model(_) => Self::Artifact,
                // The module index outgrew the budget its builds declare.
                E::IndexLimit => Self::MemoryEstimate,
                E::Invalid(_) | E::Index(_) | E::Cancelled => Self::Internal,
            };
        }
        error
            .downcast_ref::<Self>()
            .copied()
            .unwrap_or(Self::Internal)
    }

    pub fn retryable(self) -> bool {
        matches!(self, Self::Storage | Self::Internal | Self::MemoryBusy)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::MemoryCapacity => "load-memory-capacity",
            Self::MemoryBusy => "load-memory-wait",
            Self::MemoryEstimate => "load-memory-estimate",
            Self::Artifact => "invalid-artifact",
            Self::Storage => "artifact-storage",
            Self::Publication => "artifact-publication",
            Self::Internal => "artifact-preparation",
            Self::Refused(refusal) => refusal.code(),
        }
    }

    pub fn diagnostic(self, exhausted: bool) -> p::Diagnostic {
        let disposition = if self == Self::MemoryCapacity {
            "waiting for loaded data to free memory"
        } else if !self.retryable() {
            "permanent"
        } else if exhausted {
            "retries exhausted"
        } else {
            "retrying"
        };
        p::Diagnostic {
            code: self.code().into(),
            message: format!("{self}; {disposition}"),
            path: None,
        }
    }
}
