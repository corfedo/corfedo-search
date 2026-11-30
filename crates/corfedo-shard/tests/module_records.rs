//! Section 12 holds a build's module records in partition 0 and nothing in other partitions.
mod common;
use common::*;
use corfedo_model::*;
use corfedo_shard::{layout::*, *};

fn partition(ordinal: u32, count: u32) -> ArtifactHeader {
    ArtifactHeader {
        partition: Some(Partition::new(ordinal, count).unwrap()),
        ..header()
    }
}

/// Admits or opens the bytes against a reference with their own partition.
fn read(bytes: &[u8], admission: bool) -> anyhow::Result<ShardReader> {
    let partition = decode_sections(bytes)?.0.partition;
    let fixture = reference(bytes);
    let reference = ArtifactReference::new(
        fixture.id(),
        fixture.content().clone(),
        ArtifactKind::Shard,
        fixture.format(),
        partition,
        *fixture.sha256(),
        fixture.size_bytes(),
        fixture.location().clone(),
        fixture.resident_bytes(),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fixture");
    write_artifact(&path, bytes)?;
    if admission {
        ShardReader::admit(&path, &reference)
    } else {
        ShardReader::open(&path, &reference)
    }
}

/// Module records of `len` bytes: the records without modules, padded with whitespace.
fn records_of(len: usize) -> Vec<u8> {
    let mut bytes = records();
    let close = bytes.pop().unwrap();
    bytes.resize(len - 1, b' ');
    bytes.push(close);
    bytes
}

#[test]
fn partition_zero_holds_the_records_on_their_own_page() {
    let bytes = encode_shard(&header(), vec![input("a.rs", "fn a() {}\n")], records()).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    assert_eq!(open(&bytes).unwrap().module_records(), records());
    assert_eq!(
        section(&bytes, SECTION_MODULE_RECORDS).start % PAGE_ALIGN,
        0
    );
    let other = encode_shard(&partition(1, 2), vec![input("b.rs", "fn b() {}\n")], vec![]).unwrap();
    verify_artifact_semantics(&other).unwrap();
    assert!(read(&other, true).unwrap().module_records().is_empty());
    assert!(section(&other, SECTION_MODULE_RECORDS).is_empty());
}

#[test]
fn partition_zero_without_files_holds_the_records() {
    let bytes = encode_shard(&partition(0, 2), vec![], records()).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let reader = read(&bytes, true).unwrap();
    assert_eq!((reader.file_count(), reader.symbol_count()), (0, 0));
    assert_eq!(reader.token_postings().posting_count(), 0);
    assert_eq!(reader.module_records(), records());
}

#[test]
fn records_over_the_metadata_limit_are_rejected() {
    let at_limit = records_of(MAX_METADATA_BYTES);
    let bytes = encode_shard(&header(), vec![], at_limit).unwrap();
    assert_eq!(
        admit(&bytes).unwrap().module_records().len(),
        MAX_METADATA_BYTES
    );
    assert!(encode_shard(&header(), vec![], records_of(MAX_METADATA_BYTES + 1)).is_err());
    let over = replace(
        &fixture(),
        SECTION_MODULE_RECORDS,
        records_of(MAX_METADATA_BYTES + 1),
    );
    assert!(admit(&over).is_err());
    assert!(open_only(&over).is_err());
}

#[test]
fn records_in_another_partition_are_rejected() {
    assert!(encode_shard(&partition(1, 2), vec![], records()).is_err());
    let bytes = encode_shard(&partition(1, 2), vec![], vec![]).unwrap();
    read(&bytes, true).unwrap();
    for records in [records(), b" ".to_vec()] {
        let changed = replace(&bytes, SECTION_MODULE_RECORDS, records);
        let changed_header = decode_sections(&changed).unwrap().0;
        assert_eq!(changed_header, partition(1, 2));
        assert!(read(&changed, true).is_err());
        assert!(read(&changed, false).is_err());
        assert!(verify_artifact_semantics(&changed).is_err());
    }
}

#[test]
fn semantic_verification_checks_the_shape_of_the_records() {
    let name = |len: usize| {
        format!(
            r#"{{"repository_name":"{}","modules":[]}}"#,
            "n".repeat(len)
        )
    };
    for records in [
        String::new(),
        "[]".into(),
        "{".into(),
        r#"{"modules":[]}"#.into(),
        r#"{"repository_name":"acme/repo"}"#.into(),
        r#"{"repository_name":"acme/repo","modules":{}}"#.into(),
        r#"{"repository_name":7,"modules":[]}"#.into(),
        r#" ["acme/repo",[]]"#.into(),
        name(0),
        name(257),
    ] {
        let bytes = replace(
            &fixture(),
            SECTION_MODULE_RECORDS,
            records.clone().into_bytes(),
        );
        // Admission checks the length; the records' decoder checks their content.
        admit(&bytes).unwrap();
        assert!(verify_artifact_semantics(&bytes).is_err(), "{records}");
    }
    let bytes = replace(&fixture(), SECTION_MODULE_RECORDS, name(256).into_bytes());
    verify_artifact_semantics(&bytes).unwrap();
}
