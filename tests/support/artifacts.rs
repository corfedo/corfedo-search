#![allow(dead_code)]
use corfedo_model::*;
use sha2::{Digest, Sha256};
pub fn content() -> ContentIdentity {
    ContentIdentity {
        tenant_id: "10000000-0000-4000-8000-000000000001".parse().unwrap(),
        repository_id: RepositoryId::new(42).unwrap(),
        build: BuildAttemptIdentity {
            build_id: "20000000-0000-4000-8000-000000000001".parse().unwrap(),
            attempt: BuildAttemptNumber::new(3).unwrap(),
        },
        revision: SourceRevision::new("a".repeat(40)).unwrap(),
    }
}

pub fn id() -> ArtifactId {
    "30000000-0000-4000-8000-000000000001".parse().unwrap()
}

pub fn reference(bytes: &[u8], backend: &str, key: &str) -> ArtifactReference {
    ArtifactReference::new(
        id(),
        content(),
        ArtifactKind::Shard,
        ArtifactFormatVersion::new(1).unwrap(),
        Some(Partition::new(0, 1).unwrap()),
        Sha256::digest(bytes).into(),
        bytes.len() as u64,
        StorageLocation::new(backend.into(), StorageKey::new(key.into()).unwrap()).unwrap(),
        // Support artifacts are stored and verified, never loaded by a search node.
        1,
    )
    .unwrap()
}
