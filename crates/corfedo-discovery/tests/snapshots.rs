//! Building a snapshot from module records: one build per repository in ascending repository id,
//! within the index limit, and stopped by cancellation.
mod common;
use common::*;
use corfedo_discovery::{index::*, *};
use corfedo_model::*;

fn builder(max_index_bytes: Option<usize>, cancellation: &Cancellation) -> SnapshotBuilder {
    SnapshotBuilder::for_records(tenant(), max_index_bytes, cancellation).unwrap()
}

fn add(
    b: &mut SnapshotBuilder,
    id: u64,
    name: &str,
    build: u128,
    modules: &[corfedo_module_extract::ModuleMetadata],
) -> Result<(), DiscoveryError> {
    b.add_records(
        BuildPin::from(&content(id, build)),
        records(id, name, modules),
    )
}

#[test]
fn index_limits_and_cancellation_fail_explicitly() {
    let one = || vec![repository(1, "repo", 1, vec![module(1, "src", "term", 1)])];
    assert!(matches!(
        build(one(), Some(1), &Cancellation::default()),
        Err(DiscoveryError::IndexLimit)
    ));
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        build(one(), Some(1024 * 1024), &cancelled),
        Err(DiscoveryError::Cancelled)
    ));
    assert!(matches!(
        SnapshotBuilder::for_records(tenant(), Some(0), &Cancellation::default()),
        Err(DiscoveryError::Invalid(_))
    ));
}

#[test]
fn an_empty_snapshot_ranks_nothing() {
    let s = snapshot(vec![]);
    assert_eq!(s.module_count(), 0);
    assert!(s.builds().is_empty());
    assert!(order(&s, &[1], "term").is_empty());
}

#[test]
fn extracted_generated_client_imports_are_accepted() {
    let names: Vec<String> = (0..400)
        .map(|i| format!("BrowserGeneratedData{i}"))
        .collect();
    let imports = [
        format!("{} ./types.gen", names.join(" ")),
        "client ./client".into(),
    ];
    let mut extractor = corfedo_module_extract::ModuleExtractor::new(
        repo(1),
        corfedo_module_extract::EvidenceBudget::default(),
    );
    extractor
        .add_file(
            &RepositoryPath::new("client/src/api/generated/sdk.gen.ts".into()).unwrap(),
            "",
            true,
            &[],
            &imports,
        )
        .unwrap();
    let modules = extractor.finish();
    let limit = corfedo_module_extract::limits::IMPORT_BYTES;
    assert!(modules.iter().all(|m| {
        m.imports
            .iter()
            .chain(&m.import_terms)
            .all(|s| s.len() <= limit)
    }));
    assert!(modules[0].imports.iter().any(|s| s == "client ./client"));
    assert!(ModuleRecords::decode(&payload("repo", &modules), repo(1)).is_ok());
}

#[test]
fn builds_are_added_once_in_ascending_repository_order() {
    let first = [module(1, "src", "term", 0)];
    let second = [module(2, "src", "term", 0)];
    let mut b = builder(None, &Cancellation::default());
    add(&mut b, 2, "two", 2, &second).unwrap();
    assert!(matches!(
        add(&mut b, 1, "one", 1, &first),
        Err(DiscoveryError::Invalid("artifact order"))
    ));
    let mut b = builder(None, &Cancellation::default());
    add(&mut b, 1, "one", 1, &first).unwrap();
    assert!(matches!(
        add(&mut b, 1, "one", 3, &first),
        Err(DiscoveryError::Invalid("artifact order"))
    ));
}

#[test]
fn records_without_modules_keep_their_build() {
    let mut b = builder(None, &Cancellation::default());
    add(&mut b, 1, "acme/valid", 1, &[module(1, "src", "jwt", 0)]).unwrap();
    add(&mut b, 2, "acme/empty", 2, &[]).unwrap();
    let s = b.finish().unwrap();
    assert_eq!(
        s.builds(),
        vec![
            BuildPin::from(&content(1, 1)),
            BuildPin::from(&content(2, 2))
        ]
    );
    assert_eq!(s.module_count(), 1);
    assert_eq!(s.repository_count(), 2);
    assert_eq!(s.catalog()[&repo(2)], "acme/empty");
}

#[test]
fn the_index_limit_stops_the_build_when_the_retained_bytes_pass_it() {
    let first = [module(1, "src", "term", 0)];
    let second: Vec<_> = (0..1000)
        .map(|i| module(2, &format!("src/m{i}"), "term", 0))
        .collect();
    let mut b = builder(None, &Cancellation::default());
    add(&mut b, 1, "one", 1, &first).unwrap();
    let after_first = b.retained_bytes();
    add(&mut b, 2, "two", 2, &second).unwrap();
    let after_second = b.retained_bytes();
    assert!(after_second > after_first + 8 * 1024);
    let limit = after_first as usize + 4 * 1024;
    let mut b = builder(Some(limit), &Cancellation::default());
    add(&mut b, 1, "one", 1, &first).unwrap();
    // The writer's threads write the index files meanwhile, so the build passes the limit when
    // the modules are added or, with the files still unwritten then, when it finishes.
    let stopped = add(&mut b, 2, "two", 2, &second).and_then(|()| b.finish().map(drop));
    assert!(matches!(stopped, Err(DiscoveryError::IndexLimit)));
}

#[test]
fn a_cancelled_build_stops_before_the_next_module() {
    let cancellation = Cancellation::default();
    let mut b = builder(None, &cancellation);
    add(&mut b, 1, "one", 1, &[module(1, "src", "term", 0)]).unwrap();
    cancellation.cancel();
    assert!(matches!(
        add(&mut b, 2, "two", 2, &[module(2, "src", "term", 0)]),
        Err(DiscoveryError::Cancelled)
    ));
    let mut b = builder(None, &cancellation);
    add(&mut b, 1, "one", 1, &[]).unwrap();
    assert!(matches!(b.finish(), Err(DiscoveryError::Cancelled)));
}
