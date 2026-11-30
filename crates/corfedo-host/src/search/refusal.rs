use corfedo_protocol::engine as p;

/// Why the node refused an assignment snapshot or one of its entries. After a refused snapshot the node keeps serving
/// its previous authority and reports the refusal until it accepts a later snapshot; a refused entry is reported failed
/// in readiness. Public diagnostics contain these bounded categories, never artifact locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AssignmentRefusal {
    #[error("assignment is older than the node's authority")]
    Stale,
    #[error("assignment exceeds the node's placement count")]
    AssignmentCapacity,
    #[error("artifact exceeds the node's artifact limits")]
    ArtifactLimits,
    #[error("artifact uses a storage backend the node does not have")]
    StorageBackend,
    #[error("authority records exceed the node's capacity")]
    AuthorityCapacity,
    #[error("invalid assignment")]
    Invalid,
}

impl AssignmentRefusal {
    pub fn classify(error: &anyhow::Error) -> Self {
        error
            .downcast_ref::<Self>()
            .copied()
            .unwrap_or(Self::Invalid)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Stale => "stale-assignment",
            Self::AssignmentCapacity => "assignment-capacity",
            Self::ArtifactLimits => "artifact-limits",
            Self::StorageBackend => "storage-backend",
            Self::AuthorityCapacity => "authority-capacity",
            Self::Invalid => "invalid-assignment",
        }
    }

    pub fn report(self, snapshot_revision: u64) -> p::AssignmentRefusal {
        p::AssignmentRefusal {
            snapshot_revision,
            diagnostic: Some(p::Diagnostic {
                code: self.code().into(),
                message: self.to_string(),
                path: None,
            }),
        }
    }
}
