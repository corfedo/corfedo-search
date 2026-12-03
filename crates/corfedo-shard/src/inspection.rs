//! Container and provenance checks of an artifact's leading bytes, without hashing.
use crate::{ArtifactHeader, MAX_ARTIFACT_BYTES, MAX_METADATA_BYTES};
use anyhow::{Result, ensure};
use corfedo_model::{ArtifactKind, ArtifactReference};
use std::{fs::File, os::unix::fs::FileExt, path::Path};

/// Leading bytes read for the header, the section table and the identity record, which
/// follows the table.
const LEADING_BYTES: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactLayout {
    pub header: ArtifactHeader,
    pub section_bytes: Vec<u64>,
}

/// Checks the size, the container header and directory and the identity record against
/// `reference`, reading only the artifact's leading bytes. Padding, section contents and the
/// checksum are not read: an artifact is hashed once, when it is admitted.
pub fn inspect_artifact(path: &Path, reference: &ArtifactReference) -> Result<ArtifactLayout> {
    let len = reference.size_bytes();
    ensure!(len <= MAX_ARTIFACT_BYTES, "artifact byte budget");
    let file = File::open(path)?;
    ensure!(file.metadata()?.len() == len, "artifact size");
    let mut bytes = vec![0u8; len.min(LEADING_BYTES) as usize];
    file.read_exact_at(&mut bytes, 0)?;
    let ranges = crate::format::decode_section_table(&bytes, usize::try_from(len)?, false)?;
    let header = crate::format::decode_container_identity(&bytes, &ranges)?;
    header.check_reference(reference)?;
    if header.kind != ArtifactKind::Shard {
        ensure!(ranges[1].len() <= MAX_METADATA_BYTES, "dataset budget");
    }
    Ok(ArtifactLayout {
        header,
        section_bytes: ranges.iter().map(|r| r.len() as u64).collect(),
    })
}
