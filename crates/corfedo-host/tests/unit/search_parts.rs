//! Assembly of assignment parts: a set takes effect at its last part, part 0 drops an incomplete
//! set, and a part that breaks the rule drops its set until the next part 0.
use super::*;
use corfedo_protocol::parts::{MAX_ENTRY_BYTES, pack};

fn node() -> p::NodeIdentity {
    p::NodeIdentity {
        node_id: "node".into(),
        incarnation: vec![1; 16],
    }
}

fn entry(id: u32, key: usize) -> p::SearchPlacement {
    p::SearchPlacement {
        artifact: Some(p::ArtifactReference {
            artifact_id: id.to_be_bytes().repeat(4),
            location: Some(p::StorageLocation {
                backend: "local".into(),
                key: "k".repeat(key),
            }),
            ..Default::default()
        }),
        assignment_revision: 1,
    }
}

/// A set of three parts.
fn set(revision: u64) -> (p::AssignmentSnapshot, Vec<p::AssignmentPart>) {
    let snapshot = p::AssignmentSnapshot {
        node: Some(node()),
        snapshot_revision: revision,
        search: (0..2500).map(|i| entry(i, 900)).collect(),
    };
    let parts = pack(snapshot.clone());
    assert_eq!(parts.len(), 3);
    (snapshot, parts)
}

#[test]
fn a_set_takes_effect_at_its_last_part() {
    let (snapshot, parts) = set(4);
    let mut assembly = Assembly::default();
    let mut results: Vec<_> = parts.into_iter().map(|p| assembly.add(p)).collect();
    assert_eq!(results.pop(), Some(Assembled::Set(snapshot)));
    assert!(results.iter().all(|r| *r == Assembled::Pending));
}

#[test]
fn part_zero_drops_an_incomplete_set() {
    let (_, first) = set(4);
    let (next, second) = set(5);
    let mut assembly = Assembly::default();
    assert_eq!(assembly.add(first[0].clone()), Assembled::Pending);
    assert_eq!(assembly.add(first[1].clone()), Assembled::Pending);
    let results: Vec<_> = second.into_iter().map(|p| assembly.add(p)).collect();
    assert_eq!(results.last(), Some(&Assembled::Set(next)));
}

#[test]
fn a_part_out_of_order_drops_its_set_until_the_next_part_zero() {
    let (_, broken) = set(4);
    let (next, parts) = set(5);
    let mut assembly = Assembly::default();
    assert_eq!(assembly.add(broken[0].clone()), Assembled::Pending);
    assert_eq!(assembly.add(broken[2].clone()), Assembled::Invalid(4));
    assert_eq!(assembly.add(broken[1].clone()), Assembled::Pending);
    let results: Vec<_> = parts.into_iter().map(|p| assembly.add(p)).collect();
    assert_eq!(results.last(), Some(&Assembled::Set(next)));
}

#[test]
fn parts_must_agree_on_revision_count_and_node() {
    for change in [
        |p: &mut p::AssignmentPart| p.snapshot_revision += 1,
        |p: &mut p::AssignmentPart| p.part_count += 1,
        |p: &mut p::AssignmentPart| p.node.as_mut().unwrap().node_id.push('x'),
    ] {
        let (_, parts) = set(4);
        let mut assembly = Assembly::default();
        assembly.add(parts[0].clone());
        let mut second = parts[1].clone();
        change(&mut second);
        assert!(matches!(assembly.add(second), Assembled::Invalid(_)));
    }
}

#[test]
fn an_entry_over_the_bound_or_a_part_count_over_the_limit_is_invalid() {
    let mut assembly = Assembly::default();
    let big = pack(p::AssignmentSnapshot {
        node: Some(node()),
        snapshot_revision: 6,
        search: vec![entry(1, MAX_ENTRY_BYTES)],
    });
    assert_eq!(assembly.add(big[0].clone()), Assembled::Invalid(6));
    let (_, mut parts) = set(7);
    parts[0].part_count = MAX_PARTS as u32 + 1;
    assert_eq!(assembly.add(parts[0].clone()), Assembled::Invalid(7));
}
