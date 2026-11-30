mod common;
use common::*;
use corfedo_model::*;
use corfedo_shard::*;
#[test]
fn inspection_checks_container_and_identity_without_hashing() {
    let bytes = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("artifact");
    std::fs::write(&path, &bytes).unwrap();
    let inspected = inspect_artifact(&path, &reference(&bytes)).unwrap();
    let (header, ranges) = decode_sections(&bytes).unwrap();
    assert_eq!(inspected.header, header);
    assert_eq!(
        inspected.section_bytes,
        ranges.iter().map(|r| r.len() as u64).collect::<Vec<_>>()
    );
    let identity = ranges[0].start;
    for at in [
        0,
        8,
        12,
        16,
        20,
        24,
        40,
        identity,
        identity + 60,
        identity + 90,
    ] {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        std::fs::write(&path, &changed).unwrap();
        assert!(inspect_artifact(&path, &reference(&bytes)).is_err(), "{at}");
    }
    // Section contents are not read: the checksum is checked once, at admission.
    let mut source = bytes.clone();
    let last = source.len() - 1;
    source[last] ^= 1;
    std::fs::write(&path, &source).unwrap();
    assert!(inspect_artifact(&path, &reference(&bytes)).is_ok());
    assert!(ShardReader::admit(&path, &reference(&bytes)).is_err());
}

#[test]
fn dataset_inspection_validates_reserved_words_and_identity() {
    use sha2::{Digest, Sha256};
    let mut h = header();
    h.kind = ArtifactKind::Dependencies;
    h.partition = None;
    let bytes = encode_dataset(&h, &vec!["module payload"]).unwrap();
    let reference = |b: &[u8]| {
        ArtifactReference::new(
            h.artifact_id,
            h.content.clone(),
            h.kind,
            ArtifactFormatVersion::new(1).unwrap(),
            None,
            Sha256::digest(b).into(),
            b.len() as u64,
            StorageLocation::new("local".into(), StorageKey::new("module".into()).unwrap())
                .unwrap(),
            0,
        )
        .unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("module");
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        inspect_artifact(&path, &reference(&bytes))
            .unwrap()
            .section_bytes
            .len(),
        2
    );
    let mut changed = bytes.clone();
    changed[12] = 3;
    std::fs::write(&path, &changed).unwrap();
    assert!(inspect_artifact(&path, &reference(&changed)).is_err());
    let mut kind = bytes;
    kind[24 + 2 * 24] = 4;
    std::fs::write(&path, &kind).unwrap();
    assert!(inspect_artifact(&path, &reference(&kind)).is_err());
}

#[test]
fn inspection_does_not_grant_semantic_or_future_path_authority() {
    let mut bytes = fixture();
    let at = section(&bytes, 4).start;
    put32(&mut bytes, at + 4, 1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("artifact");
    std::fs::write(&path, &bytes).unwrap();
    assert!(inspect_artifact(&path, &reference(&bytes)).is_ok());
    assert!(verify_artifact_semantics(&bytes).is_err());
    std::fs::write(&path, b"different size").unwrap();
    assert!(ShardReader::open(&path, &reference(&bytes)).is_err());
}
