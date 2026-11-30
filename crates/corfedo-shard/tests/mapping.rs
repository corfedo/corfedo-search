#[path = "../src/mapping.rs"]
mod mapping;

use mapping::Mapping;
use std::{fs::File, io::Write, os::unix::fs::PermissionsExt, path::Path};

fn commit(path: &Path, bytes: &[u8]) {
    let mut file = File::create_new(path).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444)).unwrap();
}

#[test]
fn maps_exact_file_bytes_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("artifact");
    let bytes = b"mapped UTF-8: \xc3\xa9\n";
    commit(&path, bytes);
    let mapping = Mapping::open(&path, bytes.len() as u64).unwrap();
    assert_eq!(mapping.len(), bytes.len() as u64);
    assert_eq!(mapping.bytes(), bytes);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o444
    );
}

#[test]
fn empty_file_needs_no_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty");
    commit(&path, b"");
    let mapping = Mapping::open(&path, 0).unwrap();
    assert_eq!(mapping.len(), 0);
    assert_eq!(mapping.bytes(), b"");
}

#[test]
fn rejects_size_mismatch_and_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("artifact");
    commit(&path, b"abc");
    for expected in [0, 2, 4, u64::MAX] {
        assert!(Mapping::open(&path, expected).is_err());
    }
    assert!(Mapping::open(&dir.path().join("missing"), 0).is_err());
}

#[test]
fn mapping_survives_unlink_and_new_artifact_commit() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old-generation");
    commit(&old, b"original");
    let mapping = Mapping::open(&old, 8).unwrap();
    std::fs::remove_file(&old).unwrap();
    let new = dir.path().join("new-generation");
    commit(&new, b"replacement");
    let replacement = Mapping::open(&new, 11).unwrap();
    assert_eq!(mapping.bytes(), b"original");
    assert_eq!(replacement.bytes(), b"replacement");
}
