#![allow(dead_code)]
#[path = "../../../../tests/support/artifacts.rs"]
mod support;
use corfedo_model::*;
use corfedo_shard::*;
use std::os::unix::fs::PermissionsExt;
pub fn header() -> ArtifactHeader {
    ArtifactHeader {
        content: support::content(),
        artifact_id: support::id(),
        kind: ArtifactKind::Shard,
        partition: Some(Partition::new(0, 1).unwrap()),
    }
}

/// The module index of partition 0 without modules.
pub fn records() -> Vec<u8> {
    ModuleIndexBuilder::new("acme/repo", vec!["repo".into()], vec!["acm".into()])
        .unwrap()
        .finish()
        .unwrap()
}

pub fn input(path: &str, text: &str) -> FileInput {
    let extraction = corfedo_extract::LanguageRegistry::new()
        .extract(path, text.as_bytes())
        .unwrap();
    FileInput {
        path: RepositoryPath::new(path.into()).unwrap(),
        language: extraction.language.unwrap_or("text".into()),
        content: text.as_bytes().to_vec(),
        symbols: extraction.symbols,
        class: Default::default(),
    }
}

pub fn reference(bytes: &[u8]) -> ArtifactReference {
    support::reference(bytes, "local", "fixture.corfedo")
}

fn read(
    bytes: &[u8],
    read: fn(&std::path::Path, &ArtifactReference) -> anyhow::Result<ShardReader>,
) -> anyhow::Result<ShardReader> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fixture");
    std::fs::write(&path, bytes)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))?;
    read(&path, &reference(bytes))
}

/// Admits the bytes, then opens them as a cache load would.
pub fn open(bytes: &[u8]) -> anyhow::Result<ShardReader> {
    read(bytes, ShardReader::admit)?;
    read(bytes, ShardReader::open)
}

pub fn admit(bytes: &[u8]) -> anyhow::Result<ShardReader> {
    read(bytes, ShardReader::admit)
}

/// Opens without admission checks.
pub fn open_only(bytes: &[u8]) -> anyhow::Result<ShardReader> {
    read(bytes, ShardReader::open)
}

pub fn fixture() -> Vec<u8> {
    encode_shard(
        &header(),
        vec![
            input("a.rs", "struct Café;\nimpl Café { fn run() {} }\n"),
            input("b.rs", "fn beta() {}\n"),
        ],
        records(),
    )
    .unwrap()
}

pub fn section(bytes: &[u8], id: u32) -> std::ops::Range<usize> {
    decode_sections(bytes).unwrap().1[id as usize - 1].clone()
}

pub fn replace(bytes: &[u8], id: u32, value: Vec<u8>) -> Vec<u8> {
    let (header, ranges) = decode_sections(bytes).unwrap();
    let mut sections: Vec<_> = ranges[1..]
        .iter()
        .map(|r| bytes[r.clone()].to_vec())
        .collect();
    sections[id as usize - 2] = value;
    encode_sections(&header, &sections).unwrap()
}

pub fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

pub fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}
