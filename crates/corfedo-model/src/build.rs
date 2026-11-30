use crate::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseExpiry {
    seconds: i64,
    nanos: i32,
}

impl LeaseExpiry {
    pub fn new(seconds: i64, nanos: i32) -> Result<Self, ModelError> {
        if !(1..=253_402_300_799).contains(&seconds) || !(0..1_000_000_000).contains(&nanos) {
            return Err(ModelError("lease expiry"));
        }
        Ok(Self { seconds, nanos })
    }

    pub fn seconds(self) -> i64 {
        self.seconds
    }

    pub fn nanos(self) -> i32 {
        self.nanos
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildLease {
    pub expires_at: LeaseExpiry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptAuthority {
    pub node: NodeIdentity,
    pub build: BuildAttemptIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildFailureKind {
    Fetch,
    Extraction,
    Storage,
    Cancelled,
    ResourceLimit,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildFailure {
    pub kind: BuildFailureKind,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildOutcome {
    Success(ArtifactReference),
    Failure(BuildFailure),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildCompletion {
    authority: AttemptAuthority,
    id: CompletionId,
    outcome: BuildOutcome,
}

impl BuildCompletion {
    pub fn new(
        authority: AttemptAuthority,
        id: CompletionId,
        outcome: BuildOutcome,
    ) -> Result<Self, ModelError> {
        if let BuildOutcome::Success(manifest) = &outcome
            && (manifest.kind() != ArtifactKind::BuildManifest
                || manifest.content().build != authority.build)
        {
            return Err(ModelError("completion manifest"));
        }
        Ok(Self {
            authority,
            id,
            outcome,
        })
    }

    pub fn authority(&self) -> &AttemptAuthority {
        &self.authority
    }

    pub fn id(&self) -> CompletionId {
        self.id
    }

    pub fn outcome(&self) -> &BuildOutcome {
        &self.outcome
    }
}
