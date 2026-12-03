#![allow(dead_code)]
use corfedo_discovery::{index::*, *};
use corfedo_model::*;
use corfedo_module_extract::*;
pub fn tenant() -> TenantId {
    "11111111-1111-4111-8111-111111111111".parse().unwrap()
}

pub fn repo(id: u64) -> RepositoryId {
    RepositoryId::new(id).unwrap()
}

pub fn scope(ids: &[u64]) -> ReadScope {
    ReadScope::new(tenant(), ids.iter().map(|r| repo(*r)))
}

pub fn content(id: u64, build: u128) -> ContentIdentity {
    ContentIdentity {
        tenant_id: tenant(),
        repository_id: repo(id),
        build: BuildAttemptIdentity {
            build_id: uuid::Uuid::from_u128(build + 1)
                .to_string()
                .parse()
                .unwrap(),
            attempt: BuildAttemptNumber::new(1).unwrap(),
        },
        revision: SourceRevision::new("a".repeat(40)).unwrap(),
    }
}

pub fn module(repo_id: u64, path: &str, term: &str, quality: u32) -> ModuleMetadata {
    ModuleMetadata {
        identity: ModuleIdentity {
            repository_id: repo(repo_id),
            path: path.into(),
        },
        filenames: vec!["My Handler.rs".into()],
        identifiers: vec![(term.into(), 3)],
        imports: vec!["framework.http.Handler".into()],
        import_terms: vec!["framework".into(), "http".into()],
        concepts: vec![Concept {
            name: term.into(),
            confidence_millis: 900,
        }],
        file_count: 1,
        source_file_count: 1,
        total_lines: 20,
        symbol_count: 2,
        has_entrypoint: false,
        quality_millis: quality,
        category: "source".into(),
        diagnostics: vec![],
    }
}

/// Partition 0 of build `build` of repository `id`, with the module index of `name` and
/// `modules`, admitted from a temporary file.
pub fn partition_zero(
    id: u64,
    build: u128,
    name: &str,
    modules: &[ModuleMetadata],
) -> std::sync::Arc<corfedo_shard::ShardReader> {
    use corfedo_shard::*;
    use sha2::Digest;
    let content = content(id, build);
    let artifact_id: ArtifactId = uuid::Uuid::from_u128(build + (u128::from(id) << 64))
        .to_string()
        .parse()
        .unwrap();
    let partition = Some(Partition::new(0, 1).unwrap());
    let header = ArtifactHeader {
        content: content.clone(),
        artifact_id,
        kind: ArtifactKind::Shard,
        partition,
    };
    let index = encode_module_index(name, modules).unwrap();
    let bytes = encode_shard(&header, vec![], index).unwrap();
    let reference = ArtifactReference::new(
        artifact_id,
        content,
        ArtifactKind::Shard,
        ArtifactFormatVersion::new(FORMAT_VERSION).unwrap(),
        partition,
        sha2::Sha256::digest(&bytes).into(),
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
    std::sync::Arc::new(ShardReader::admit(&path, &reference).unwrap())
}

/// The one-build segment of a partition 0, uncharged.
pub fn segment(reader: std::sync::Arc<corfedo_shard::ShardReader>) -> Segment {
    Segment::build(reader, |_| Ok(None)).unwrap()
}

/// A repository's build for [`snapshot`]: its id, name, build and modules.
pub struct Repository {
    pub id: u64,
    pub name: String,
    pub build: u128,
    pub modules: Vec<ModuleMetadata>,
}

pub fn repository(id: u64, name: &str, build: u128, modules: Vec<ModuleMetadata>) -> Repository {
    Repository {
        id,
        name: name.into(),
        build,
        modules,
    }
}

/// An index of the repositories' builds, one uncharged segment each, at assignment revision 1.
pub fn snapshot(repositories: Vec<Repository>) -> DiscoverySnapshot {
    let revision = AssignmentRevision::new(1).unwrap();
    let segments = repositories
        .iter()
        .map(|r| {
            (
                revision,
                segment(partition_zero(r.id, r.build, &r.name, &r.modules)),
            )
        })
        .collect();
    DiscoverySnapshot::new(tenant())
        .update(&[], &[], segments)
        .unwrap()
}

/// The index with all its segments merged into one, uncharged.
pub fn compacted(index: &DiscoverySnapshot) -> DiscoverySnapshot {
    let inputs = index.segments().to_vec();
    let merged = index.merge(&inputs, &Overlap::unlimited(), 4).unwrap();
    index
        .replacement(&inputs, merged.into_iter().collect(), None)
        .unwrap()
        .fund(None)
        .0
}

pub fn meter(max_work_units: u64) -> WorkMeter {
    WorkMeter::new(
        ExecutionBudget {
            deadline_ms: 60_000,
            max_work_units,
        },
        Cancellation::default(),
    )
    .unwrap()
}

/// The ranking of `text` over the repositories `ids` and the work it spent.
pub fn rank(
    snapshot: &DiscoverySnapshot,
    ids: &[u64],
    text: &str,
    prefer_tests: bool,
) -> (ModuleRanking, u64) {
    let mut meter = meter(1 << 30);
    let ranking = snapshot
        .rank_modules(&scope(ids), text, prefer_tests, &mut meter)
        .unwrap();
    (ranking, meter.summary().work_units)
}

pub fn ranked(ranking: ModuleRanking) -> Vec<ModuleKey> {
    match ranking {
        ModuleRanking::Ranked(modules) => modules,
        ModuleRanking::Stopped => panic!("the ranking stopped"),
    }
}

/// The modules ranked for `text` over the repositories `ids`.
pub fn order(snapshot: &DiscoverySnapshot, ids: &[u64], text: &str) -> Vec<ModuleKey> {
    ranked(rank(snapshot, ids, text, false).0)
}

pub fn key(id: u64, directory: &str) -> ModuleKey {
    ModuleKey {
        repository_id: repo(id),
        directory: directory.into(),
    }
}
