//! The authority record is checked against the bound the node reads it with before it is written.
use super::*;

fn snapshot(key_bytes: usize) -> p::AssignmentSnapshot {
    p::AssignmentSnapshot {
        snapshot_revision: 1,
        search: vec![p::SearchPlacement {
            artifact: Some(p::ArtifactReference {
                location: Some(p::StorageLocation {
                    backend: "local".into(),
                    key: "k".repeat(key_bytes),
                }),
                ..Default::default()
            }),
            assignment_revision: 1,
        }],
        ..Default::default()
    }
}

#[test]
fn a_record_the_node_could_not_read_back_is_refused() {
    let authority = Authority::default();
    let within = authority.record(&snapshot(1024), &BTreeSet::new()).unwrap();
    assert!((within.len() as u64) < AUTHORITY_RECORD_BYTES);
    let error = authority
        .record(&snapshot(AUTHORITY_RECORD_BYTES as usize), &BTreeSet::new())
        .unwrap_err();
    assert_eq!(
        AssignmentRefusal::classify(&error),
        AssignmentRefusal::AuthorityCapacity
    );
}
