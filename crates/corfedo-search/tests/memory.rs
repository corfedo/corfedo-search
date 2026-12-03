mod common;
use common::*;
use corfedo_model::*;
use corfedo_search::registry::{Compaction, InstallToken, Placement, PreparedShard, ShardRegistry};
use corfedo_search::superindex::{CompactionError, Overlap};
use std::sync::Arc;

#[test]
fn reader_and_retired_segments_are_charged_to_their_actual_owners() {
    let f = fixture(identity(1, 1), 0, 1, vec![file("lib.rs", "fn alpha() {}")]);
    let budget = MemoryBudget::new(8 * 1024 * 1024);
    let reservation = budget
        .reserve(8 * 1024 * 1024, MemoryClass::Loading)
        .unwrap();
    let reader = Arc::try_unwrap(f.reader).ok().unwrap();
    let prepared = PreparedShard::with_memory_charge(reader, reservation).unwrap();
    let registry = ShardRegistry::new();
    let token = registry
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
    registry.install_prepared(&token, prepared).unwrap();
    let old = registry.snapshot(tenant());
    let reader = old
        .active_build(&BuildPin::from(f.reference.content()))
        .unwrap()[0]
        .reader
        .clone();
    let reader_charge = reader.memory_charge_bytes().unwrap();
    assert!(budget.usage().used > reader_charge);
    assert_eq!(budget.mapped_bytes(), f.reference.size_bytes());
    let evidence = old.superindex().clone();
    registry
        .set_desired(tenant(), PlacementSnapshotRevision::new(2).unwrap(), vec![])
        .unwrap();
    drop((registry, old));
    assert!(budget.usage().used > reader_charge);
    // The one-shard segment reads its keys from the shard, so the superindex that holds it
    // keeps the reader, and the reader's charge and mapping, until it is dropped.
    drop(reader);
    assert_eq!(
        budget.usage().classes[MemoryClass::Reader as usize],
        reader_charge
    );
    assert_eq!(budget.mapped_bytes(), f.reference.size_bytes());
    assert!(budget.usage().classes[MemoryClass::Superindex as usize] > 0);
    assert!(evidence.slots().contains(&Some(f.reference.id())));
    drop(evidence);
    assert_eq!(budget.mapped_bytes(), 0);
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn a_compaction_on_a_full_node_runs_in_the_overlap_pool_and_keeps_the_declared_share_charged() {
    let budget = MemoryBudget::new(16 * 1024 * 1024);
    let registry = ShardRegistry::new();
    let fixtures: Vec<_> = (1..=3)
        .map(|i| {
            fixture(
                identity(i, i as u128),
                0,
                1,
                vec![file("a.rs", "alpha beta gamma")],
            )
        })
        .collect();
    let tokens = registry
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
    for (token, f) in tokens.iter().map(|t| {
        (
            t,
            fixtures
                .iter()
                .find(|f| f.reference.id() == t.artifact.id())
                .unwrap(),
        )
    }) {
        // The fixture reader is shared, so prepare a second owner through encoded bytes.
        let input = fixture_with_id(
            f.reference.content().clone(),
            0,
            1,
            vec![file("a.rs", "alpha beta gamma")],
            f.reference.id(),
        );
        let prepared = PreparedShard::with_memory_charge(
            Arc::try_unwrap(input.reader).ok().unwrap(),
            budget.reserve(1024 * 1024, MemoryClass::Loading).unwrap(),
        )
        .unwrap();
        registry.install_prepared(token, prepared).unwrap();
    }
    let old = registry.snapshot(tenant());
    let index = old.superindex();
    let declared: u64 = old
        .active()
        .flat_map(|(_, shards)| shards)
        .map(|s| s.reader.superindex_bytes())
        .sum();
    // Each shard's declared superindex share is charged: its one-shard segment and its slack.
    let superindex = || budget.usage().classes[MemoryClass::Superindex as usize];
    assert!(index.slack_bytes() > 0);
    assert_eq!(superindex(), index.segment_bytes() + index.slack_bytes());
    assert_eq!(superindex(), declared);
    // Managed memory is full; the compaction uses only the overlap pool.
    let blocker = budget
        .reserve(
            budget.usage().capacity - budget.usage().used,
            MemoryClass::Building,
        )
        .unwrap();
    let pool = MemoryBudget::new(1024 * 1024);
    let overlap = Overlap {
        budget: Some(pool.clone()),
        limit: pool.usage().capacity,
    };
    let compaction = || Compaction::Merge(index.segments().to_vec());
    // Overlap that other owners hold defers it.
    let held = pool
        .reserve(pool.usage().capacity, MemoryClass::Building)
        .unwrap();
    assert!(matches!(
        ShardRegistry::prepare_compaction(&old, compaction(), &overlap, 1),
        Err(CompactionError::Memory(MemoryError::Busy))
    ));
    assert_eq!(pool.usage().used, pool.usage().capacity);
    drop(held);
    let prepared = ShardRegistry::prepare_compaction(&old, compaction(), &overlap, 1)
        .unwrap()
        .unwrap();
    assert!(registry.commit_compaction(tenant(), prepared).unwrap());
    let next = registry.snapshot(tenant());
    assert_eq!(next.superindex().segment_count(), 1);
    // The new segment and the slack of its shards take the inputs' managed charges; the
    // replaced segments, which the old snapshot still holds, moved to the overlap pool.
    assert_eq!(budget.usage().used, budget.usage().capacity);
    assert_eq!(
        superindex(),
        next.superindex().segment_bytes() + next.superindex().slack_bytes()
    );
    assert_eq!(superindex(), declared);
    assert_eq!(pool.usage().used, index.segment_bytes());
    drop(old);
    assert_eq!(pool.usage().used, 0);
    drop((blocker, next, registry));
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn ordinal_tables_are_outside_the_budget_so_publications_and_removals_need_no_free_memory() {
    let budget = MemoryBudget::new(16 * 1024 * 1024);
    let registry = ShardRegistry::new();
    let fixtures: Vec<_> = (1..=2)
        .map(|i| {
            fixture(
                identity(i, i as u128),
                0,
                1,
                vec![file("a.rs", "alpha beta gamma")],
            )
        })
        .collect();
    let placements = |fixtures: &[Fixture]| {
        fixtures
            .iter()
            .map(|f| Placement {
                artifact: f.reference.clone(),
                assignment_revision: AssignmentRevision::new(1).unwrap(),
            })
            .collect::<Vec<_>>()
    };
    let tokens = registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            placements(&fixtures),
        )
        .unwrap();
    // The fixture reader is shared, so each load prepares its own owner from encoded bytes.
    let prepare = |token: &InstallToken| {
        let f = fixtures
            .iter()
            .find(|f| f.reference.id() == token.artifact.id())
            .unwrap();
        let input = fixture_with_id(
            f.reference.content().clone(),
            0,
            1,
            vec![file("a.rs", "alpha beta gamma")],
            f.reference.id(),
        );
        PreparedShard::with_memory_charge(
            Arc::try_unwrap(input.reader).ok().unwrap(),
            budget.reserve(1024 * 1024, MemoryClass::Loading).unwrap(),
        )
        .unwrap()
    };
    let batch: Vec<_> = tokens.iter().map(|t| (t.clone(), prepare(t))).collect();
    let reload = prepare(&tokens[0]);
    let full = || {
        budget
            .reserve(
                budget.usage().capacity - budget.usage().used,
                MemoryClass::Building,
            )
            .unwrap()
    };
    let blocker = full();
    assert!(
        registry
            .install_batch(tenant(), batch)
            .into_iter()
            .all(|r| r.is_ok())
    );
    // A reload removes the shard's ordinal and adds a new one in the same table copy.
    registry.install_prepared(&tokens[0], reload).unwrap();
    let loaded = registry.snapshot(tenant());
    assert_eq!(loaded.superindex().ordinal_universe(), 3);
    assert_eq!(loaded.superindex().len(), 2);
    drop(blocker);
    let blocker = full();
    registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(2).unwrap(),
            placements(&fixtures[..1]),
        )
        .unwrap();
    let current = registry.snapshot(tenant());
    assert_eq!(current.superindex().len(), 1);
    // The removed shard's slack is released at once; its segment stays charged while the
    // loaded snapshot holds it.
    let freed = loaded.superindex().slack_bytes() - current.superindex().slack_bytes();
    assert!(freed > 0);
    assert_eq!(budget.usage().used, budget.usage().capacity - freed);
    drop((blocker, loaded));
    assert_eq!(
        budget.usage().classes[MemoryClass::Superindex as usize],
        current.superindex().segment_bytes() + current.superindex().slack_bytes()
    );
}

#[test]
fn a_shard_declares_its_reader_and_superindex_share() {
    use corfedo_search::superindex::{Segment, Superindex};
    for files in [
        vec![file("a.rs", "fn alpha() {}")],
        (0..40)
            .map(|i| {
                file(
                    &format!("src/{i}.rs"),
                    &format!("fn f{i}() {{ let v{i} = {i}; }}"),
                )
            })
            .collect(),
        vec![declarations(
            "src/d.rs",
            &[
                ("alpha", corfedo_extract::SymbolType::Function),
                ("Gamma", corfedo_extract::SymbolType::Class),
                ("beta", corfedo_extract::SymbolType::Impl),
            ],
        )],
    ] {
        let f = fixture(identity(1, 1), 0, 1, files);
        let reader = f.reader.memory_charge_bytes().unwrap();
        let declared = f.reference.resident_bytes();
        // The segment that reads the shard's keys holds its owner and language keys, within the
        // shard's superindex share.
        let single = Segment::single(f.reader.clone());
        assert!(
            single.memory_charge_bytes() + 2 * std::mem::size_of::<usize>() as u64
                <= corfedo_shard::SEGMENT_FIXED_BYTES + f.reader.one_shard_key_list_bytes()
        );
        assert!(single.memory_charge_bytes() <= f.reader.superindex_bytes());
        // The shard declares its reader and the bound of its keys in any segment, which covers
        // them encoded as a segment of their own.
        let mut index = Superindex::default();
        index.insert(f.reference.id(), single).unwrap();
        let encoded = index
            .merge(index.segments(), u64::MAX, &Overlap::unlimited(), 1)
            .unwrap()
            .unwrap();
        let encoded = encoded.segment();
        assert_eq!(declared, reader + f.reader.superindex_bytes());
        assert!(reader + encoded.memory_charge_bytes() <= declared);
    }
}

#[test]
fn a_shard_load_holds_its_language_key_list_within_the_transient_allowance() {
    use corfedo_shard::SHARD_LOAD_BYTES;
    let f = fixture(
        identity(1, 1),
        0,
        1,
        vec![file("src/a.rs", "fn s() {}\n"), {
            let mut text = file("README.md", "text\n");
            text.language = "markdown".into();
            text
        }],
    );
    // The load builds the language keys, a list of one entry per language table entry.
    let list = (f.reader.language_keys().capacity() * std::mem::size_of::<u32>()) as u64;
    assert_eq!(f.reader.one_shard_key_list_bytes(), list);
    let per_entry = list / u64::from(f.reader.language_count());
    assert!(per_entry > 0);
    // At the language table's limit of 1024 entries, the list fits the allowance.
    assert!(per_entry * 1024 <= SHARD_LOAD_BYTES);
    // The load fits a charge of the shard's declared bytes and the allowance.
    let resident = f.reference.resident_bytes();
    let budget = MemoryBudget::new(resident + SHARD_LOAD_BYTES);
    let charge = budget
        .reserve(resident + SHARD_LOAD_BYTES, MemoryClass::Loading)
        .unwrap();
    let reader = Arc::try_unwrap(f.reader).ok().unwrap();
    let prepared = PreparedShard::with_memory_charge(reader, charge).unwrap();
    assert!(budget.usage().used <= resident);
    drop(prepared);
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn a_load_that_declares_less_than_its_superindex_share_fails() {
    use corfedo_search::superindex::Segment;
    use corfedo_shard::{ShardReader, encode_shard};
    use sha2::{Digest, Sha256};
    let files = || vec![file("a.rs", "alpha beta gamma delta")];
    let f = fixture(identity(1, 1), 1, 2, files());
    // Enough for the reader and the one-shard segment, less than the superindex share.
    let reader = f.reader.memory_charge_bytes().unwrap();
    let resident = reader + Segment::single(f.reader.clone()).memory_charge_bytes();
    assert!(resident < reader + f.reader.superindex_bytes());
    let bytes = encode_shard(f.reader.header(), files(), vec![]).unwrap();
    let r = &f.reference;
    let reference = ArtifactReference::new(
        r.id(),
        r.content().clone(),
        ArtifactKind::Shard,
        r.format(),
        r.partition(),
        Sha256::digest(&bytes).into(),
        bytes.len() as u64,
        r.location().clone(),
        resident,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shard");
    std::fs::write(&path, &bytes).unwrap();
    let reader = ShardReader::admit(&path, &reference).unwrap();
    let budget = MemoryBudget::new(resident);
    let load = budget.reserve(resident, MemoryClass::Loading).unwrap();
    assert!(matches!(
        PreparedShard::with_memory_charge(reader, load),
        Err(MemoryError::Underestimated)
    ));
}

#[test]
fn merged_segments_stay_within_what_their_shards_declare() {
    use corfedo_search::SearchEngine;
    let text = "fn alpha() { let beta = gamma(delta); }";
    // Shards with the same keys, then shards with keys of their own.
    let fixtures: Vec<Fixture> = (0..150u64)
        .map(|i| {
            let content = if i < 40 {
                text.to_owned()
            } else {
                format!("fn f{i}() {{ let v{i} = w{i}; }}")
            };
            fixture(
                identity(i + 1, u128::from(i)),
                0,
                1,
                vec![file("a.rs", &content)],
            )
        })
        .collect();
    let engine = SearchEngine::new();
    install(&engine, &fixtures, 1);
    let declared: u64 = fixtures.iter().map(|f| f.reader.superindex_bytes()).sum();
    // The registry refuses a merged segment above what its shards declare.
    engine.registry().compact(tenant()).unwrap();
    let index = engine.registry().snapshot(tenant()).superindex().clone();
    assert_eq!(index.segment_count(), 1);
    assert!(index.segment_bytes() <= declared);
}
