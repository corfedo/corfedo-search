//! Container and provenance checks through read-only mappings, without hashing.
use crate::{ArtifactHeader, MAX_ARTIFACT_BYTES, MAX_METADATA_BYTES, mapping::Mapping};
use anyhow::{Result, ensure};
use corfedo_model::{ArtifactKind, ArtifactReference};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactLayout {
    pub header: ArtifactHeader,
    pub section_bytes: Vec<u64>,
}

/// Checks the size, the container header and directory and the identity record against
/// `reference`. Padding, section contents and the checksum are not read: an artifact is
/// hashed once, when it is admitted.
pub fn inspect_artifact(path: &Path, reference: &ArtifactReference) -> Result<ArtifactLayout> {
    ensure!(
        reference.size_bytes() <= MAX_ARTIFACT_BYTES,
        "artifact byte budget"
    );
    let mapping = Mapping::open(path, reference.size_bytes())?;
    let bytes = mapping.bytes();
    let ranges = crate::format::decode_section_table(bytes, bytes.len(), false)?;
    let header = crate::format::decode_container_identity(bytes, &ranges)?;
    header.check_reference(reference)?;
    if header.kind != ArtifactKind::Shard {
        ensure!(ranges[1].len() <= MAX_METADATA_BYTES, "dataset budget");
    }
    Ok(ArtifactLayout {
        header,
        section_bytes: ranges.iter().map(|r| r.len() as u64).collect(),
    })
}
