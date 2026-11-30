//! The module share that module records declare covers the index memory they retain alone and
//! with other builds.
mod common;
use common::*;
use corfedo_discovery::index::{
    MODULE_INDEX_BASE_BYTES, module_index_budget, module_records_resident_bytes,
};

#[test]
fn an_index_retains_less_than_its_budget() {
    let repositories: Vec<_> = (1..=6)
        .map(|repo| {
            let modules = (0..repo * 20)
                .map(|i| {
                    module(
                        repo,
                        &format!("src/m{i}"),
                        &format!("term{i} word{}", i % 7),
                        500,
                    )
                })
                .collect();
            repository(repo, &format!("org/repo-{repo}"), 1, modules)
        })
        .collect();
    let shares: Vec<u64> = repositories
        .iter()
        .map(|r| module_records_resident_bytes(&payload(&r.name, &r.modules)).unwrap())
        .collect();
    for (r, share) in repositories.iter().zip(&shares) {
        let alone = snapshot(vec![repository(r.id, &r.name, r.build, r.modules.clone())]);
        assert!(alone.memory_charge_bytes() <= *share);
    }
    let budget = module_index_budget(shares.iter().copied());
    assert_eq!(budget, shares.iter().sum::<u64>() + MODULE_INDEX_BASE_BYTES);
    let index = build(repositories, Some(budget as usize), &Default::default()).unwrap();
    assert!(index.memory_charge_bytes() <= budget);
}
