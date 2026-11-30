use crate::layout::{DATASET_SECTIONS, SHARD_SECTIONS, align_to, section_alignment};
use anyhow::{Context, Result, bail, ensure};
use corfedo_model::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::{
    io::{Read, Write},
    ops::Range,
    path::Path,
};

pub const FORMAT_VERSION: u32 = 1;
pub const MAGIC: &[u8; 8] = b"CORFEDO\0";
pub const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_METADATA_BYTES: usize = 32 * 1024 * 1024;
/// Length of the binary identity record in section 1.
pub const IDENTITY_RECORD: usize = 112;
const HEADER: usize = 24;
const ENTRY: usize = 24;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactHeader {
    pub content: ContentIdentity,
    pub artifact_id: ArtifactId,
    pub kind: ArtifactKind,
    pub partition: Option<Partition>,
}

impl ArtifactHeader {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (self.kind == ArtifactKind::Shard) == self.partition.is_some(),
            "artifact partition mismatch"
        );
        Ok(())
    }

    pub fn check_reference(&self, reference: &ArtifactReference) -> Result<()> {
        ensure!(
            self.content == *reference.content()
                && self.artifact_id == reference.id()
                && self.kind == reference.kind()
                && self.partition == reference.partition()
                && reference.format().get() == FORMAT_VERSION,
            "artifact header/reference mismatch"
        );
        Ok(())
    }
}

/// The artifact format's own kind codes in the identity record. They are part of the on-disk format and
/// independent of the protocol's `ArtifactKind` values, which the protocol mapping converts to and from
/// [`ArtifactKind`] by name.
fn kind_code(kind: ArtifactKind) -> u32 {
    match kind {
        ArtifactKind::Shard => 1,
        ArtifactKind::Dependencies => 2,
        ArtifactKind::BuildManifest => 4,
        ArtifactKind::Credentials => 5,
    }
}

/// The fixed identity record: kind, revision length, artifact, tenant and build UUIDs,
/// repository, attempt, partition and the revision's object ID bytes.
pub fn encode_identity(header: &ArtifactHeader) -> Result<[u8; IDENTITY_RECORD]> {
    header.validate()?;
    let hex = header.content.revision.as_str().as_bytes();
    let mut revision = [0u8; 32];
    for (i, pair) in hex.as_chunks::<2>().0.iter().enumerate() {
        revision[i] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    let (ordinal, count) = header
        .partition
        .map_or((0, 0), |p| (p.ordinal(), p.count()));
    let mut out = [0u8; IDENTITY_RECORD];
    out[0..4].copy_from_slice(&kind_code(header.kind).to_le_bytes());
    out[4..8].copy_from_slice(&(hex.len() as u32 / 2).to_le_bytes());
    out[8..24].copy_from_slice(header.artifact_id.as_uuid().as_bytes());
    out[24..40].copy_from_slice(header.content.tenant_id.as_uuid().as_bytes());
    out[40..56].copy_from_slice(header.content.build.build_id.as_uuid().as_bytes());
    out[56..64].copy_from_slice(&header.content.repository_id.get().to_le_bytes());
    out[64..68].copy_from_slice(&header.content.build.attempt.get().to_le_bytes());
    out[68..72].copy_from_slice(&ordinal.to_le_bytes());
    out[72..76].copy_from_slice(&count.to_le_bytes());
    out[80..112].copy_from_slice(&revision);
    Ok(out)
}

fn nibble(c: u8) -> Result<u8> {
    Ok(match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => bail!("revision hex"),
    })
}

pub fn decode_identity(bytes: &[u8]) -> Result<ArtifactHeader> {
    ensure!(bytes.len() == IDENTITY_RECORD, "identity record length");
    let u32_le = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("identity"));
    let kind = match u32_le(0) {
        1 => ArtifactKind::Shard,
        2 => ArtifactKind::Dependencies,
        4 => ArtifactKind::BuildManifest,
        5 => ArtifactKind::Credentials,
        _ => bail!("identity kind"),
    };
    let revision_len = u32_le(4) as usize;
    ensure!(
        matches!(revision_len, 20 | 32)
            && bytes[80 + revision_len..].iter().all(|b| *b == 0)
            && u32_le(76) == 0,
        "identity revision length/reserved"
    );
    let uuid = |at: usize| uuid_from_bytes(&bytes[at..at + 16]);
    let mut revision = String::with_capacity(revision_len * 2);
    for b in &bytes[80..80 + revision_len] {
        revision.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        revision.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    let (ordinal, count) = (u32_le(68), u32_le(72));
    let partition = if kind == ArtifactKind::Shard {
        Some(Partition::new(ordinal, count)?)
    } else {
        ensure!(ordinal == 0 && count == 0, "identity partition");
        None
    };
    Ok(ArtifactHeader {
        content: ContentIdentity {
            tenant_id: uuid(24)?.try_into()?,
            repository_id: RepositoryId::new(u64::from_le_bytes(
                bytes[56..64].try_into().expect("identity"),
            ))?,
            build: BuildAttemptIdentity {
                build_id: uuid(40)?.try_into()?,
                attempt: BuildAttemptNumber::new(u32_le(64))?,
            },
            revision: SourceRevision::new(revision)?,
        },
        artifact_id: uuid(8)?.try_into()?,
        kind,
        partition,
    })
}

/// Canonical aligned sections: the identity record, then `sections` in id order.
pub fn encode_sections(header: &ArtifactHeader, sections: &[Vec<u8>]) -> Result<Vec<u8>> {
    let identity = encode_identity(header)?;
    let count = if header.kind == ArtifactKind::Shard {
        SHARD_SECTIONS
    } else {
        DATASET_SECTIONS
    };
    ensure!(sections.len() + 1 == count, "required section count");
    let all: Vec<&[u8]> = std::iter::once(identity.as_slice())
        .chain(sections.iter().map(Vec::as_slice))
        .collect();
    let mut offsets = Vec::with_capacity(count);
    let mut end = HEADER + count * ENTRY;
    for (i, s) in all.iter().enumerate() {
        let start = align_to(end, section_alignment(count, i as u32 + 1));
        offsets.push(start);
        end = start
            .checked_add(s.len())
            .context("artifact size overflow")?;
    }
    ensure!(
        end as u64 <= MAX_ARTIFACT_BYTES,
        "artifact exceeds byte limit"
    );
    let mut out = Vec::with_capacity(end);
    out.extend(MAGIC);
    out.extend(FORMAT_VERSION.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend((count as u32).to_le_bytes());
    out.extend(0u32.to_le_bytes());
    for (i, (s, offset)) in all.iter().zip(&offsets).enumerate() {
        out.extend((i as u32 + 1).to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend((*offset as u64).to_le_bytes());
        out.extend((s.len() as u64).to_le_bytes());
    }
    for (s, offset) in all.iter().zip(offsets) {
        out.resize(offset, 0);
        out.extend_from_slice(s);
    }
    Ok(out)
}

/// Validates the header and directory against the artifact length: ids, flags, the
/// alignment rule and exact tiling. `data` must hold at least the directory; padding
/// bytes are read only when `padding` is set.
pub(crate) fn decode_section_table(
    data: &[u8],
    artifact_len: usize,
    padding: bool,
) -> Result<Vec<Range<usize>>> {
    ensure!(
        artifact_len >= HEADER && artifact_len as u64 <= MAX_ARTIFACT_BYTES && data.len() >= HEADER,
        "artifact size"
    );
    ensure!(&data[..8] == MAGIC, "artifact magic");
    ensure!(
        u32_at(data, 8)? == FORMAT_VERSION && u32_at(data, 12)? == 0 && u32_at(data, 20)? == 0,
        "version/reserved header"
    );
    let n = u32_at(data, 16)? as usize;
    ensure!(
        n == DATASET_SECTIONS || n == SHARD_SECTIONS,
        "section count"
    );
    let mut expected = HEADER + n * ENTRY;
    ensure!(expected <= data.len(), "section table bounds");
    let mut ranges = Vec::with_capacity(n);
    for i in 0..n {
        let p = HEADER + i * ENTRY;
        ensure!(
            u32_at(data, p)? == i as u32 + 1 && u32_at(data, p + 4)? == 0,
            "section ID/flags"
        );
        let offset = usize::try_from(u64_at(data, p + 8)?)?;
        let len = usize::try_from(u64_at(data, p + 16)?)?;
        let end = offset.checked_add(len).context("section overflow")?;
        ensure!(
            offset == align_to(expected, section_alignment(n, i as u32 + 1)) && end <= artifact_len,
            "section overlap/gap/bounds"
        );
        if padding {
            ensure!(
                data.get(expected..offset)
                    .is_some_and(|padding| padding.iter().all(|b| *b == 0)),
                "section padding"
            );
        }
        ranges.push(offset..end);
        expected = end;
    }
    ensure!(expected == artifact_len, "trailing artifact bytes");
    Ok(ranges)
}

/// Decodes the container and the identity record of complete artifact bytes,
/// including padding, and checks that the section count agrees with the kind.
pub fn decode_sections(data: &[u8]) -> Result<(ArtifactHeader, Vec<Range<usize>>)> {
    let ranges = decode_section_table(data, data.len(), true)?;
    let header = decode_container_identity(data, &ranges)?;
    Ok((header, ranges))
}

pub(crate) fn decode_container_identity(
    data: &[u8],
    ranges: &[Range<usize>],
) -> Result<ArtifactHeader> {
    let header = decode_identity(data.get(ranges[0].clone()).context("identity bounds")?)?;
    let expected = if header.kind == ArtifactKind::Shard {
        SHARD_SECTIONS
    } else {
        DATASET_SECTIONS
    };
    ensure!(ranges.len() == expected, "required sections");
    Ok(header)
}

pub fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(at..at.checked_add(4).context("offset overflow")?)
            .context("u32 bounds")?
            .try_into()?,
    ))
}

pub fn u64_at(data: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        data.get(at..at.checked_add(8).context("offset overflow")?)
            .context("u64 bounds")?
            .try_into()?,
    ))
}

/// Bounded JSON component payload behind the binary identity record.
pub fn encode_dataset<T: Serialize>(header: &ArtifactHeader, value: &T) -> Result<Vec<u8>> {
    ensure!(header.kind != ArtifactKind::Shard, "dataset kind");
    let payload = serde_json::to_vec(value)?;
    ensure!(payload.len() <= MAX_METADATA_BYTES, "dataset budget");
    encode_sections(header, &[payload])
}

pub fn decode_dataset<T: serde::de::DeserializeOwned>(
    data: &[u8],
    reference: &ArtifactReference,
) -> Result<T> {
    verify_bytes(data, reference)?;
    decode_verified_dataset(data, reference)
}

/// Decodes dataset bytes that [`verify_bytes`] already checked against `reference`.
pub fn decode_verified_dataset<T: serde::de::DeserializeOwned>(
    data: &[u8],
    reference: &ArtifactReference,
) -> Result<T> {
    let (h, s) = decode_sections(data)?;
    h.check_reference(reference)?;
    ensure!(h.kind != ArtifactKind::Shard, "dataset kind");
    ensure!(s[1].len() <= MAX_METADATA_BYTES, "dataset budget");
    Ok(serde_json::from_slice(&data[s[1].clone()])?)
}

pub fn verify_bytes(data: &[u8], reference: &ArtifactReference) -> Result<()> {
    ensure!(
        data.len() as u64 == reference.size_bytes()
            && <[u8; 32]>::from(Sha256::digest(data)) == *reference.sha256(),
        "artifact checksum/size"
    );
    Ok(())
}

pub fn write_artifact(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() as u64 <= MAX_ARTIFACT_BYTES, "artifact budget");
    let parent = path.parent().context("artifact directory")?;
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path();
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o444))?;
    match temp.persist_noclobber(path) {
        Ok(_) => {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut f = std::fs::File::open(path)?;
            let mut actual = Vec::new();
            std::io::Read::by_ref(&mut f)
                .take(MAX_ARTIFACT_BYTES + 1)
                .read_to_end(&mut actual)?;
            ensure!(actual == bytes, "immutable artifact conflict");
        }
        Err(e) => return Err(e.error.into()),
    };
    Ok(())
}
