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

/// The module records object of a build's partition 0 with this name and these modules.
pub fn payload(name: &str, modules: &[ModuleMetadata]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "repository_name": name, "modules": modules })).unwrap()
}

pub fn records(id: u64, name: &str, modules: &[ModuleMetadata]) -> ModuleRecords {
    ModuleRecords::decode(&payload(name, modules), repo(id)).unwrap()
}

/// A repository's build for [`build`]: its id, name, build and modules.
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

/// Builds a snapshot of the repositories' module records, added in ascending repository id.
pub fn build(
    mut repositories: Vec<Repository>,
    max_index_bytes: Option<usize>,
    cancellation: &Cancellation,
) -> Result<DiscoverySnapshot, DiscoveryError> {
    repositories.sort_by_key(|r| r.id);
    let mut builder = SnapshotBuilder::for_records(tenant(), max_index_bytes, cancellation)?;
    for r in repositories {
        builder.add_records(
            BuildPin::from(&content(r.id, r.build)),
            records(r.id, &r.name, &r.modules),
        )?;
    }
    builder.finish()
}

pub fn snapshot(repositories: Vec<Repository>) -> DiscoverySnapshot {
    build(repositories, None, &Cancellation::default()).unwrap()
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
