//! The module records of a build's partition 0 decode with the checks of their name and modules.
mod common;
use common::*;
use corfedo_discovery::index::*;
use corfedo_model::*;
use corfedo_module_extract::ModuleMetadata;
use corfedo_shard::*;
use sha2::{Digest, Sha256};

fn object(name: &str, modules: &[ModuleMetadata]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "repository_name": name, "modules": modules })).unwrap()
}

fn two_modules() -> Vec<ModuleMetadata> {
    vec![module(7, ".", "root", 400), module(7, "src", "term", 900)]
}

#[test]
fn records_decode_to_the_name_and_modules() {
    let records = ModuleRecords::decode(&object("acme/service", &two_modules()), repo(7)).unwrap();
    assert_eq!(records.repository_name(), "acme/service");
    assert_eq!(records.modules(), two_modules());
    let empty = ModuleRecords::decode(&object("acme/empty", &[]), repo(7)).unwrap();
    assert!(empty.modules().is_empty());
}

#[test]
fn records_are_a_json_object_within_the_metadata_limit() {
    let modules = serde_json::to_value(two_modules()).unwrap();
    let positional = serde_json::to_vec(&serde_json::json!(["acme/service", modules])).unwrap();
    // The derived deserializer takes the positional array.
    let derived: (String, Vec<ModuleMetadata>) = serde_json::from_slice(&positional).unwrap();
    assert_eq!(derived.1, two_modules());
    assert!(ModuleRecords::decode(&positional, repo(7)).is_err());
    assert!(module_records_resident_bytes(&positional).is_err());
    let mut padded = object("acme/service", &[]);
    padded.splice(
        0..0,
        std::iter::repeat_n(b' ', MAX_METADATA_BYTES - padded.len()),
    );
    assert!(ModuleRecords::decode(&padded, repo(7)).is_ok());
    assert!(module_records_resident_bytes(&padded).is_ok());
    padded.insert(0, b' ');
    assert!(ModuleRecords::decode(&padded, repo(7)).is_err());
    assert!(module_records_resident_bytes(&padded).is_err());
}

#[test]
fn every_module_artifact_check_rejects_records() {
    let decode = |bytes: &[u8]| ModuleRecords::decode(bytes, repo(7));
    assert!(decode(b"").is_err());
    assert!(decode(b"[]").is_err());
    assert!(decode(br#"{"modules":[]}"#).is_err());
    assert!(decode(br#"{"repository_name":"acme/service"}"#).is_err());
    assert!(decode(&object("", &[])).is_err());
    assert!(decode(&object(&"n".repeat(257), &[])).is_err());
    assert!(decode(&object(&"n".repeat(256), &[])).is_ok());
    assert!(decode(&object("acme\nservice", &[])).is_err());
    let rejected = |change: fn(&mut Vec<ModuleMetadata>)| {
        let mut modules = two_modules();
        change(&mut modules);
        decode(&object("acme/service", &modules)).is_err()
    };
    assert!(rejected(|m| m[1].identity.repository_id = repo(8)));
    assert!(rejected(|m| m[1].identity.path = ".".into()));
    assert!(rejected(|m| m[1].identity.path = "../src".into()));
    assert!(rejected(|m| m[1].quality_millis = 1001));
    assert!(rejected(|m| m[1].concepts[0].confidence_millis = 1001));
    assert!(rejected(|m| m[1].filenames = vec!["a/b.rs".into()]));
    assert!(rejected(|m| m[1].identifiers = vec![("term".into(), 0)]));
}

/// Admits a shard of repository 7 holding `records` in section 12.
fn shard(ordinal: u32, count: u32, records: Vec<u8>) -> ShardReader {
    let content = content(7, 1);
    let artifact_id = uuid::Uuid::from_u128(u128::from(ordinal) + 1)
        .to_string()
        .parse()
        .unwrap();
    let partition = Some(Partition::new(ordinal, count).unwrap());
    let header = ArtifactHeader {
        content: content.clone(),
        artifact_id,
        kind: ArtifactKind::Shard,
        partition,
    };
    let bytes = encode_shard(&header, vec![], records).unwrap();
    let reference = ArtifactReference::new(
        artifact_id,
        content,
        ArtifactKind::Shard,
        ArtifactFormatVersion::new(FORMAT_VERSION).unwrap(),
        partition,
        Sha256::digest(&bytes).into(),
        bytes.len() as u64,
        StorageLocation::new(
            "local".into(),
            StorageKey::new("shard.corfedo".into()).unwrap(),
        )
        .unwrap(),
        shard_resident_bytes(&bytes).unwrap(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shard.corfedo");
    write_artifact(&path, &bytes).unwrap();
    ShardReader::admit(&path, &reference).unwrap()
}

#[test]
fn a_shard_has_records_in_partition_zero_only() {
    let reader = shard(0, 2, object("acme/service", &two_modules()));
    let records = ModuleRecords::from_shard(&reader).unwrap().unwrap();
    assert_eq!(records.repository_name(), "acme/service");
    assert_eq!(records.modules(), two_modules());
    let reader = shard(1, 2, vec![]);
    assert!(ModuleRecords::from_shard(&reader).unwrap().is_none());
    let mut foreign = two_modules();
    foreign[0].identity.repository_id = repo(8);
    // Shard admission checks the section's length; the decoder checks its records.
    let reader = shard(0, 1, object("acme/service", &foreign));
    assert!(ModuleRecords::from_shard(&reader).is_err());
}
