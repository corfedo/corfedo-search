use corfedo_model::*;
const UUID: &str = "11111111-2222-4333-8444-555555555555";
#[test]
fn nonzero_ids_and_revisions() {
    assert!(RepositoryId::new(0).is_err());
    assert_eq!(RepositoryId::new(u64::MAX).unwrap().get(), u64::MAX);
    assert!(BuildAttemptNumber::new(0).is_err());
    assert!(AssignmentRevision::new(0).is_err());
    assert!(PlacementSnapshotRevision::new(0).is_err());
    assert!(ArtifactFormatVersion::new(0).is_err());
}

#[test]
fn uuid_ids_are_canonical_and_non_nil() {
    assert_eq!(UUID.parse::<TenantId>().unwrap().to_string(), UUID);
    assert!(UUID.parse::<BuildId>().is_ok());
    assert!(UUID.parse::<ArtifactId>().is_ok());
    assert!(UUID.parse::<NodeIncarnation>().is_ok());
    assert!(UUID.parse::<CompletionId>().is_ok());
    for s in [
        "",
        "not-a-uuid",
        "00000000-0000-0000-0000-000000000000",
        "11111111222243338444555555555555",
        "AAAAAAAA-2222-4333-8444-555555555555",
    ] {
        assert!(s.parse::<TenantId>().is_err(), "{s}");
    }
}

#[test]
fn repository_paths_keep_git_names_and_reject_unsafe_components() {
    for path in [
        "src/my file.rs",
        "snapshots/Error during planning: limit out of range.snap",
        "C:/a",
        "a\\b",
        "*?\"<>|",
    ] {
        assert_eq!(RepositoryPath::new(path.into()).unwrap().as_str(), path);
    }
    for path in [
        "",
        "/abs",
        "../escape",
        "a/../b",
        "./b",
        "a//b",
        "a/",
        "a\0b",
        "Icon\r",
        "a\nb",
    ] {
        assert!(RepositoryPath::new(path.into()).is_err(), "{path:?}");
    }
    assert!(RepositoryPath::new("a".repeat(4096)).is_ok());
    assert!(RepositoryPath::new("a".repeat(4097)).is_err());
}

#[test]
fn storage_keys_also_reject_drive_letters_and_backslashes() {
    assert_eq!(
        StorageKey::new("builds/1.corfedo".into()).unwrap().as_str(),
        "builds/1.corfedo"
    );
    for key in ["C:/a", "s3://bucket/a", "a\\b", "", "../a", "a//b", "a\0b"] {
        assert!(StorageKey::new(key.into()).is_err(), "{key:?}");
    }
}

#[test]
fn source_revision_is_exact_and_nonzero() {
    assert!(SourceRevision::new("a".repeat(40)).is_ok());
    assert!(SourceRevision::new("b".repeat(64)).is_ok());
    for revision in [
        "main".into(),
        "A".repeat(40),
        "0".repeat(40),
        "g".repeat(40),
    ] {
        assert!(SourceRevision::new(revision).is_err());
    }
}

#[test]
fn node_id_and_geometry_are_validated() {
    assert!(NodeId::new("search.eu-1_a".into()).is_ok());
    assert!(NodeId::new("search.eu:1".into()).is_err());
    assert!(NodeId::new(".".into()).is_err());
    assert!(NodeId::new("..".into()).is_err());
    assert!(NodeId::new(" ".into()).is_err());
    assert!(NodeId::new("x".repeat(129)).is_err());
    assert!(ByteRange::new(10, 9).is_err());
    assert_eq!(ByteRange::new(10, 10).unwrap().start(), 10);
    assert!(Partition::new(0, 0).is_err());
    assert!(Partition::new(2, 2).is_err());
}
