mod common;
use common::*;
use corfedo_model::*;
use corfedo_search::{registry::*, *};
use std::sync::{Arc, Barrier};
#[test]
fn complete_partition_activation_and_snapshot_lifetime() {
    let e = SearchEngine::new();
    let f = [
        fixture(identity(1, 1), 0, 2, vec![file("src/a.rs", "alpha")]),
        fixture(identity(1, 1), 1, 2, vec![file("src/b.rs", "beta")]),
    ];
    let tokens = e
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            f.iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    e.registry()
        .install(
            &tokens[0],
            f.iter()
                .find(|f| f.reference.id() == tokens[0].artifact.id())
                .unwrap()
                .reader
                .clone(),
        )
        .unwrap();
    assert!(e.registry().snapshot(tenant()).active().next().is_none());
    e.registry()
        .install(
            &tokens[1],
            f.iter()
                .find(|f| f.reference.id() == tokens[1].artifact.id())
                .unwrap()
                .reader
                .clone(),
        )
        .unwrap();
    let old = e.registry().snapshot(tenant());
    assert_eq!(
        old.active_build(&BuildPin::from(&identity(1, 1)))
            .unwrap()
            .len(),
        2
    );
    assert_eq!(old.superindex().len(), 2);
    e.registry()
        .set_desired(tenant(), PlacementSnapshotRevision::new(2).unwrap(), vec![])
        .unwrap();
    assert!(e.registry().snapshot(tenant()).active().next().is_none());
    assert_eq!(old.numeric_totals().0, 2);
    assert_eq!(
        e.registry().install(&tokens[0], f[0].reader.clone()),
        Err(RegistryError::StaleRevision)
    );
}

#[test]
fn racing_install_drop_and_readd_obey_revision_fences() {
    for _ in 0..32 {
        let registry = Arc::new(ShardRegistry::new());
        let f = fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", "alpha")]);
        let t = registry
            .set_desired(
                tenant(),
                PlacementSnapshotRevision::new(1).unwrap(),
                vec![Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                }],
            )
            .unwrap()
            .remove(0);
        let barrier = Arc::new(Barrier::new(3));
        let a = {
            let reg = registry.clone();
            let b = barrier.clone();
            let reader = f.reader.clone();
            std::thread::spawn(move || {
                b.wait();
                let _ = reg.install(&t, reader);
            })
        };
        let b = {
            let reg = registry.clone();
            let b = barrier.clone();
            std::thread::spawn(move || {
                b.wait();
                reg.set_desired(tenant(), PlacementSnapshotRevision::new(2).unwrap(), vec![])
                    .unwrap();
            })
        };
        barrier.wait();
        a.join().unwrap();
        b.join().unwrap();
        assert!(registry.snapshot(tenant()).active().next().is_none());
        let fresh = registry
            .set_desired(
                tenant(),
                PlacementSnapshotRevision::new(3).unwrap(),
                vec![Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(3).unwrap(),
                }],
            )
            .unwrap()
            .remove(0);
        registry.install(&fresh, f.reader.clone()).unwrap();
        assert_eq!(registry.snapshot(tenant()).active().count(), 1);
    }
}

#[test]
fn invalid_placement_sets_and_readers_are_rejected() {
    let e = SearchEngine::new();
    let a = fixture(identity(1, 1), 0, 2, vec![file("src/a.rs", "a")]);
    let b = fixture(identity(1, 2), 1, 2, vec![file("src/b.rs", "b")]);
    let placements = vec![
        Placement {
            artifact: a.reference.clone(),
            assignment_revision: AssignmentRevision::new(1).unwrap(),
        },
        Placement {
            artifact: b.reference.clone(),
            assignment_revision: AssignmentRevision::new(1).unwrap(),
        },
    ];
    assert!(
        e.registry()
            .set_desired(
                tenant(),
                PlacementSnapshotRevision::new(1).unwrap(),
                placements
            )
            .is_err()
    );
    let one = fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", "alpha")]);
    let token = e
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            vec![Placement {
                artifact: one.reference.clone(),
                assignment_revision: AssignmentRevision::new(2).unwrap(),
            }],
        )
        .unwrap()
        .remove(0);
    assert_eq!(
        e.registry().install(&token, a.reader),
        Err(RegistryError::InvalidReader)
    );
}

#[test]
fn file_directory_conflicts_are_rejected() {
    let e = SearchEngine::new();
    let fixtures = [
        fixture(identity(1, 1), 0, 2, vec![file("src/file", "a")]),
        fixture(identity(1, 1), 1, 2, vec![file("src/file/child.rs", "b")]),
    ];
    let tokens = e
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            fixtures
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let first = tokens
        .iter()
        .find(|t| t.artifact == fixtures[0].reference)
        .unwrap();
    let second = tokens
        .iter()
        .find(|t| t.artifact == fixtures[1].reference)
        .unwrap();
    e.registry()
        .install(first, fixtures[0].reader.clone())
        .unwrap();
    assert_eq!(
        e.registry().install(second, fixtures[1].reader.clone()),
        Err(RegistryError::InvalidPlacement)
    );
    assert!(e.registry().snapshot(tenant()).active().next().is_none());
}

#[test]
fn prepared_shards_obey_authority_changes_before_publication() {
    let registry = ShardRegistry::new();
    let f = fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", "café alpha")]);
    let placement = Placement {
        artifact: f.reference.clone(),
        assignment_revision: AssignmentRevision::new(1).unwrap(),
    };
    let stale = registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            vec![placement.clone()],
        )
        .unwrap()
        .remove(0);
    let prepared = PreparedShard::new(f.reader.clone());
    registry
        .set_desired(tenant(), PlacementSnapshotRevision::new(2).unwrap(), vec![])
        .unwrap();
    assert_eq!(
        registry.install_prepared(&stale, PreparedShard::new(f.reader.clone())),
        Err(RegistryError::StaleRevision)
    );
    assert!(registry.snapshot(tenant()).active().next().is_none());
    let fresh = registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(3).unwrap(),
            vec![placement],
        )
        .unwrap()
        .remove(0);
    registry.install_prepared(&fresh, prepared).unwrap();
    assert_eq!(registry.snapshot(tenant()).numeric_totals().0, 1);
}

#[test]
fn prepared_segments_are_shared_across_activation_and_staged_desired_sets() {
    let registry = ShardRegistry::new();
    let f = [
        fixture(identity(1, 1), 0, 2, vec![file("src/a.rs", "café")]),
        fixture(identity(1, 1), 1, 2, vec![file("src/b.rs", "beta")]),
    ];
    let placements = f
        .iter()
        .map(|f| Placement {
            artifact: f.reference.clone(),
            assignment_revision: AssignmentRevision::new(1).unwrap(),
        })
        .collect::<Vec<_>>();
    let tokens = registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            placements.clone(),
        )
        .unwrap();
    for (i, fixture) in f.iter().enumerate() {
        let prepared = PreparedShard::new(fixture.reader.clone());
        let token = tokens
            .iter()
            .find(|t| t.artifact == fixture.reference)
            .unwrap();
        registry.install_prepared(token, prepared).unwrap();
        if i == 0 {
            assert!(registry.snapshot(tenant()).active().next().is_none());
            assert!(
                registry
                    .snapshot(tenant())
                    .loaded_shard(fixture.reference.id())
                    .is_some()
            );
        }
    }
    let old = registry.snapshot(tenant());
    let mut staged = registry.stage_desired();
    staged
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            placements,
        )
        .unwrap();
    let next = staged.snapshot(tenant());
    assert_eq!(old.superindex().segment_count(), f.len());
    assert_eq!(next.superindex().segment_count(), f.len());
    for (a, b) in old
        .superindex()
        .segments()
        .iter()
        .zip(next.superindex().segments())
    {
        assert!(a.same_payload(b));
    }
}

#[test]
fn repository_validation_cache_tracks_build_identity_and_snapshot_lifetime() {
    let engine = SearchEngine::new();
    let first = fixture(identity(1, 1), 0, 1, vec![file("old.rs", "alpha")]);
    install(&engine, &[first], 1);
    let old = engine.registry().snapshot(tenant());
    let second = fixture(
        identity(1, 2),
        0,
        1,
        vec![file("new.rs", "beta"), file("other.rs", "gamma")],
    );
    install(&engine, &[second], 2);
    let next = engine.registry().snapshot(tenant());
    assert_eq!(old.numeric_totals(), (1, 0, 5));
    assert_eq!(next.numeric_totals(), (2, 0, 9));
    let invalid = [
        fixture(identity(1, 3), 0, 2, vec![file("src", "a")]),
        fixture(identity(1, 3), 1, 2, vec![file("src/child.rs", "b")]),
    ];
    let tokens = engine
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(3).unwrap(),
            invalid
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(3).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let first = tokens
        .iter()
        .find(|t| t.artifact == invalid[0].reference)
        .unwrap();
    let second = tokens
        .iter()
        .find(|t| t.artifact == invalid[1].reference)
        .unwrap();
    engine
        .registry()
        .install_prepared(first, PreparedShard::new(invalid[0].reader.clone()))
        .unwrap();
    assert_eq!(
        engine
            .registry()
            .install_prepared(second, PreparedShard::new(invalid[1].reader.clone())),
        Err(RegistryError::InvalidPlacement)
    );
    assert_eq!(
        engine.registry().snapshot(tenant()).numeric_totals(),
        (0, 0, 0)
    );
    assert_eq!(next.numeric_totals(), (2, 0, 9));
}

#[test]
fn batch_install_checks_each_shard_independently() {
    let e = SearchEngine::new();
    let f = [
        fixture(identity(1, 1), 0, 2, vec![file("src/a.rs", "alpha")]),
        fixture(identity(1, 1), 1, 2, vec![file("src/b.rs", "beta")]),
        fixture(identity(2, 2), 0, 1, vec![file("src/c.rs", "gamma")]),
    ];
    let tokens = e
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            f.iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let reader = |t: &InstallToken| {
        f.iter()
            .find(|f| f.reference.id() == t.artifact.id())
            .unwrap()
            .reader
            .clone()
    };
    let before = e.registry().snapshot(tenant());
    let mut stale = tokens[0].clone();
    stale.assignment_revision = AssignmentRevision::new(2).unwrap();
    let mut batch: Vec<_> = tokens
        .iter()
        .map(|t| (t.clone(), PreparedShard::new(reader(t))))
        .collect();
    // A mismatched reader and a stale token fail without blocking the other shards.
    let other = tokens
        .iter()
        .find(|t| t.artifact.id() != tokens[0].artifact.id());
    batch.push((stale, PreparedShard::new(reader(&tokens[0]))));
    batch.push((
        tokens[0].clone(),
        PreparedShard::new(reader(other.unwrap())),
    ));
    let results = e.registry().install_batch(tenant(), batch);
    assert_eq!(
        results,
        vec![
            Ok(()),
            Ok(()),
            Ok(()),
            Err(RegistryError::StaleRevision),
            Err(RegistryError::InvalidReader)
        ]
    );
    let after = e.registry().snapshot(tenant());
    assert!(before.active().next().is_none());
    assert_eq!(
        after
            .active_build(&BuildPin::from(&identity(1, 1)))
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        after
            .active_build(&BuildPin::from(&identity(2, 2)))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(after.superindex().len(), 3);
    assert_eq!(after.numeric_totals().0, 3);
    assert_eq!(
        e.registry().install_batch(
            other_tenant(),
            vec![(tokens[0].clone(), PreparedShard::new(reader(&tokens[0])))]
        ),
        vec![Err(RegistryError::StaleRevision)]
    );
}

#[test]
fn several_builds_of_one_repository_load_and_unload_independently() {
    let e = SearchEngine::new();
    let f = [
        fixture(identity(1, 1), 0, 2, vec![file("src/a.rs", "old")]),
        fixture(identity(1, 1), 1, 2, vec![file("src/b.rs", "old")]),
        fixture(identity(1, 2), 0, 1, vec![file("src/a.rs", "new")]),
    ];
    install(&e, &f, 1);
    let both = e.registry().snapshot(tenant());
    let (old, new) = (
        BuildPin::from(&identity(1, 1)),
        BuildPin::from(&identity(1, 2)),
    );
    assert_eq!(both.active_build(&old).unwrap().len(), 2);
    assert_eq!(both.active_build(&new).unwrap().len(), 1);
    assert_eq!(both.superindex().len(), 3);
    assert_eq!(both.numeric_totals().0, 3);
    assert_eq!(both.unavailable_builds().count(), 0);
    e.registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            vec![Placement {
                artifact: f[2].reference.clone(),
                assignment_revision: AssignmentRevision::new(1).unwrap(),
            }],
        )
        .unwrap();
    let after = e.registry().snapshot(tenant());
    assert!(after.active_build(&old).is_none());
    assert_eq!(
        after.active_build(&new).unwrap()[0].reference(),
        &f[2].reference
    );
    assert_eq!(after.superindex().len(), 1);
    assert_eq!(after.numeric_totals().0, 1);
    assert_eq!(both.numeric_totals().0, 3);
    // Partitions of one build pin must share one content identity.
    let other_revision = ContentIdentity {
        revision: SourceRevision::new("1123456789abcdef0123456789abcdef01234567".into()).unwrap(),
        ..identity(1, 3)
    };
    let mixed = [
        fixture(identity(1, 3), 0, 2, vec![file("src/a.rs", "a")]),
        fixture(other_revision, 1, 2, vec![file("src/b.rs", "b")]),
    ];
    assert_eq!(
        e.registry().set_desired(
            tenant(),
            PlacementSnapshotRevision::new(3).unwrap(),
            mixed
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(3).unwrap(),
                })
                .collect(),
        ),
        Err(RegistryError::InvalidPlacement)
    );
}

#[test]
fn a_publication_shares_the_builds_it_does_not_change() {
    let e = SearchEngine::new();
    let f = [
        fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", "alpha")]),
        fixture(identity(2, 2), 0, 1, vec![file("src/b.rs", "beta")]),
    ];
    let placements = |revision| {
        f.iter()
            .map(|f| Placement {
                artifact: f.reference.clone(),
                assignment_revision: AssignmentRevision::new(revision).unwrap(),
            })
            .collect::<Vec<_>>()
    };
    let tokens = e
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            placements(1),
        )
        .unwrap();
    let reader = |token: &InstallToken| {
        f.iter()
            .find(|f| f.reference.id() == token.artifact.id())
            .unwrap()
            .reader
            .clone()
    };
    e.registry()
        .install(&tokens[0], reader(&tokens[0]))
        .unwrap();
    let first = e.registry().snapshot(tenant());
    let a = BuildPin::from(tokens[0].artifact.content());
    let b = BuildPin::from(tokens[1].artifact.content());
    e.registry()
        .install(&tokens[1], reader(&tokens[1]))
        .unwrap();
    let second = e.registry().snapshot(tenant());
    assert!(std::ptr::eq(
        first.active_build(&a).unwrap().as_ptr(),
        second.active_build(&a).unwrap().as_ptr()
    ));
    assert_eq!(second.active().count(), 2);
    assert_eq!(second.numeric_totals().0, 2);
    // A new authority revision that keeps both placements keeps both builds as they are.
    e.registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            placements(1),
        )
        .unwrap();
    let third = e.registry().snapshot(tenant());
    for build in [a, b] {
        assert!(std::ptr::eq(
            second.active_build(&build).unwrap().as_ptr(),
            third.active_build(&build).unwrap().as_ptr()
        ));
    }
    assert_eq!(third.numeric_totals(), second.numeric_totals());
}

#[test]
fn a_tenant_holds_up_to_the_node_assignment_cap() {
    let placements = |n: u64| -> Vec<Placement> {
        (1..=n)
            .map(|repository| {
                let id: ArtifactId = uuid::Uuid::from_u128(u128::from(repository) | 1 << 100)
                    .to_string()
                    .parse()
                    .unwrap();
                Placement {
                    artifact: ArtifactReference::new(
                        id,
                        identity(repository, 1),
                        ArtifactKind::Shard,
                        ArtifactFormatVersion::new(1).unwrap(),
                        Some(Partition::new(0, 1).unwrap()),
                        [7; 32],
                        1,
                        StorageLocation::new(
                            "local".into(),
                            StorageKey::new(format!("{id}.corfedo")).unwrap(),
                        )
                        .unwrap(),
                        1,
                    )
                    .unwrap(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                }
            })
            .collect()
    };
    let registry = ShardRegistry::new();
    let cap = MAX_NODE_ASSIGNMENTS as u64;
    assert_eq!(
        registry.set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            placements(cap + 1)
        ),
        Err(RegistryError::InvalidPlacement)
    );
    assert_eq!(
        registry
            .set_desired(
                tenant(),
                PlacementSnapshotRevision::new(2).unwrap(),
                placements(cap)
            )
            .unwrap()
            .len(),
        16_384
    );
}

/// Installs one build whose partitions hold `parts`' paths and returns whether it was placed.
fn build_placed(parts: &[&[&str]]) -> bool {
    let e = SearchEngine::new();
    let count = parts.len() as u32;
    let fixtures: Vec<_> = parts
        .iter()
        .enumerate()
        .map(|(i, paths)| {
            let files = paths.iter().map(|p| file(p, "x")).collect();
            fixture(identity(1, 1), i as u32, count, files)
        })
        .collect();
    let tokens = e
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            fixtures
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let mut last = Ok(());
    for f in &fixtures {
        let token = tokens.iter().find(|t| t.artifact == f.reference).unwrap();
        last = e.registry().install(token, f.reader.clone());
    }
    match last {
        Ok(()) => true,
        Err(RegistryError::InvalidPlacement) => false,
        Err(other) => panic!("{other:?}"),
    }
}

#[test]
fn partition_paths_are_checked_across_partitions_in_path_order() {
    // Accepted: names that only share a string prefix, in any partition order.
    assert!(build_placed(&[&["a-b", "ab/c"], &["a/c", "b"]]));
    assert!(build_placed(&[
        &["src/a.rs"],
        &["src/a.rs.bak", "src/a/rs"]
    ]));
    assert!(build_placed(&[&["z"], &["a", "m/n"], &["b/c", "y"]]));
    // A path two partitions hold.
    assert!(!build_placed(&[&["a", "c"], &["b", "c"]]));
    // A file under another file, either partition first, with paths between them.
    assert!(!build_placed(&[&["a"], &["a-b", "a/c"]]));
    assert!(!build_placed(&[&["a-b", "a/c"], &["a"]]));
    assert!(!build_placed(&[&["d/e/f"], &["d/e/f/g/h"], &["d/e/f-x"]]));
    assert!(!build_placed(&[&["p/q", "x"], &["p/q/r/s"]]));
}
