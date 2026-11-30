//! The placement rule's bounds: any set within the node's assignment count packs into the
//! derived number of parts. Readiness reports are cut into parts the same way, with every entry
//! whole in one part.
use corfedo_model::MAX_NODE_ASSIGNMENTS;
use corfedo_protocol::engine as p;
use corfedo_protocol::parts::{
    MAX_ENTRY_BYTES, MAX_PARTS, PART_BYTES, framed_len, pack, readiness_parts,
};
use prost::Message;

/// A shard entry of exactly `bytes` framed bytes, its storage key padded to the size.
fn entry(id: u32, bytes: usize) -> p::SearchPlacement {
    let mut entry = p::SearchPlacement {
        artifact: Some(p::ArtifactReference {
            artifact_id: id.to_be_bytes().repeat(4),
            content: Some(p::ContentIdentity {
                tenant_id: vec![7; 16],
                repository_id: u64::MAX,
                build: Some(p::BuildAttemptIdentity {
                    build_id: vec![9; 16].into(),
                    attempt: u32::MAX,
                }),
                source_revision: "a".repeat(64),
            }),
            kind: p::ArtifactKind::Shard as i32,
            format_version: 1,
            partition: Some(p::Partition {
                ordinal: u32::MAX - 1,
                count: u32::MAX,
            }),
            sha256: vec![1; 32],
            size_bytes: u64::MAX,
            location: Some(p::StorageLocation {
                backend: "local".into(),
                key: String::new(),
            }),
            resident_bytes: u64::MAX,
        }),
        assignment_revision: u64::MAX,
    };
    while framed_len(&entry) < bytes {
        entry
            .artifact
            .as_mut()
            .unwrap()
            .location
            .as_mut()
            .unwrap()
            .key
            .push('k');
    }
    assert_eq!(framed_len(&entry), bytes);
    entry
}

#[test]
fn the_part_limit_follows_from_the_entry_bound() {
    assert_eq!(MAX_PARTS, 16);
    let snapshot = p::AssignmentSnapshot {
        node: Some(p::NodeIdentity {
            node_id: "n".repeat(253),
            incarnation: vec![3; 16],
        }),
        snapshot_revision: u64::MAX,
        search: (0..MAX_NODE_ASSIGNMENTS as u32)
            .map(|i| entry(i, MAX_ENTRY_BYTES))
            .collect(),
    };
    let parts = pack(snapshot.clone());
    assert!(parts.len() <= MAX_PARTS, "{} parts", parts.len());
    for (i, part) in parts.iter().enumerate() {
        assert!(part.encoded_len() <= PART_BYTES);
        assert_eq!((part.part, part.part_count), (i as u32, parts.len() as u32));
        assert_eq!(part.snapshot_revision, snapshot.snapshot_revision);
        assert_eq!(part.node, snapshot.node);
    }
    let entries: Vec<_> = parts.into_iter().flat_map(|p| p.search).collect();
    assert_eq!(entries, snapshot.search);
}

#[test]
fn an_empty_set_is_one_empty_part() {
    let parts = pack(p::AssignmentSnapshot {
        snapshot_revision: 3,
        ..Default::default()
    });
    assert_eq!(parts.len(), 1);
    assert_eq!((parts[0].part, parts[0].part_count), (0, 1));
}

fn diagnostic() -> p::Diagnostic {
    p::Diagnostic {
        code: "load-memory-capacity".into(),
        message: "waiting for loaded data to free memory".into(),
        path: None,
    }
}
#[test]
fn readiness_parts_cover_every_entry_once_in_order() {
    let report = p::ReportReadinessRequest {
        node: Some(p::NodeIdentity {
            node_id: "n".repeat(253),
            incarnation: vec![3; 16],
        }),
        snapshot_revision: u64::MAX,
        artifacts: (0..MAX_NODE_ASSIGNMENTS as u32)
            .map(|i| p::ArtifactReadiness {
                artifact_id: i.to_be_bytes().repeat(4),
                assignment_revision: u64::MAX,
                state: p::PlacementState::Failed as i32,
                diagnostics: vec![diagnostic()],
            })
            .collect(),
        refusal: Some(p::AssignmentRefusal {
            snapshot_revision: u64::MAX,
            diagnostic: Some(diagnostic()),
        }),
    };
    let parts = readiness_parts(report.clone());
    assert!(parts.len() > 1, "{} parts", parts.len());
    for (i, part) in parts.iter().enumerate() {
        assert_eq!(part.node, report.node);
        assert_eq!(part.snapshot_revision, report.snapshot_revision);
        assert_eq!(part.refusal.is_some(), i == 0);
        assert!(!part.artifacts.is_empty());
        assert!(part.encoded_len() <= PART_BYTES, "part {i}");
    }
    let artifacts: Vec<_> = parts.iter().flat_map(|p| p.artifacts.clone()).collect();
    assert_eq!(artifacts, report.artifacts);
}

#[test]
fn an_empty_readiness_report_is_one_part() {
    let parts = readiness_parts(p::ReportReadinessRequest {
        snapshot_revision: 3,
        ..Default::default()
    });
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].snapshot_revision, 3);
}

/// The C# package ships these bounds as `EngineLimits`; each must equal its Rust constant.
#[test]
fn the_package_limits_equal_the_engine_constants() {
    let source = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../dotnet/Corfedo.Engine.Protocol/EngineLimits.cs"),
    )
    .unwrap();
    let shipped: std::collections::BTreeMap<&str, usize> = source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("public const int "))
        .map(|line| {
            let (name, value) = line.trim_end_matches(';').split_once(" = ").unwrap();
            let value = value
                .split('*')
                .map(|factor| factor.trim().replace('_', "").parse::<usize>().unwrap())
                .product();
            (name, value)
        })
        .collect();
    let expected = std::collections::BTreeMap::from([
        ("MaxMessageBytes", corfedo_protocol::MAX_MESSAGE_BYTES),
        ("MaxNodeAssignments", MAX_NODE_ASSIGNMENTS),
        ("MaxEntryBytes", MAX_ENTRY_BYTES),
        ("PartBytes", PART_BYTES),
        ("MaxParts", MAX_PARTS),
        (
            "ModuleIndexBaseBytes",
            corfedo_discovery::index::MODULE_INDEX_BASE_BYTES as usize,
        ),
        ("ShardLoadBytes", corfedo_shard::SHARD_LOAD_BYTES as usize),
        (
            "ModuleIndexBuildBytes",
            corfedo_discovery::index::MODULE_INDEX_BUILD_BYTES as usize,
        ),
        (
            "ModuleIndexDecodedPerShareByte",
            corfedo_discovery::index::DECODED_PER_SHARE_BYTE as usize,
        ),
        (
            "MaxRepositoryNameBytes",
            corfedo_discovery::index::MAX_REPOSITORY_NAME_BYTES,
        ),
    ]);
    assert_eq!(shipped, expected);
}
