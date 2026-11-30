//! A snapshot built from the module records of builds ranks the modules of the read scope, the
//! same records give the same ranking, and the ranking never returns a stopped ranking as
//! complete.
mod common;
use common::*;
use corfedo_discovery::{index::*, *};
use corfedo_model::*;
use corfedo_module_extract::ModuleMetadata;

/// Per repository in ascending id: id, name, build and modules. Repository 3 has no modules and
/// repository 5's name is evidence for "jwt gateway".
fn fixture() -> Vec<(u64, &'static str, u128, Vec<ModuleMetadata>)> {
    let tests = |mut m: ModuleMetadata| {
        m.category = "tests".into();
        m
    };
    vec![
        (
            1,
            "acme/kubernetes",
            11,
            vec![
                module(1, "src/auth", "jwt", 900),
                tests(module(1, "tests/auth", "jwt", 300)),
                module(1, "src/logging", "logging", 500),
                module(1, ".", "kubernetes", 200),
            ],
        ),
        (
            2,
            "acme/client-go",
            12,
            vec![
                module(2, "src/auth", "jwt", 700),
                module(2, "src/http", "handler", 600),
                tests(module(2, "test/http", "handler", 100)),
            ],
        ),
        (3, "acme/empty", 13, vec![]),
        (
            5,
            "payments/jwt-gateway",
            15,
            vec![
                module(5, "src", "routing", 400),
                module(5, "src/tokens", "jwt", 800),
            ],
        ),
    ]
}

const TEXTS: [&str; 7] = [
    "jwt auth",
    "jwt gateway",
    "logging handler",
    "kubernetes jwt",
    "framework http handler",
    "payments routing",
    "absentterm missing",
];
fn records_snapshot(max_index_bytes: Option<usize>) -> Result<DiscoverySnapshot, DiscoveryError> {
    let mut builder =
        SnapshotBuilder::for_records(tenant(), max_index_bytes, &Cancellation::default())?;
    for (id, name, build, modules) in fixture() {
        builder.add_records(
            BuildPin::from(&content(id, build)),
            records(id, name, &modules),
        )?;
    }
    builder.finish()
}

#[test]
fn records_rank_the_modules_of_the_read_scope() {
    let records = records_snapshot(None).unwrap();
    assert_eq!(records.tenant_id(), tenant());
    assert_eq!(
        records.builds(),
        fixture()
            .iter()
            .map(|(id, _, build, _)| BuildPin::from(&content(*id, *build)))
            .collect::<Vec<_>>()
    );
    assert_eq!(records.module_count(), 9);
    assert_eq!(records.repository_count(), 4);
    assert_eq!(records.catalog()[&repo(5)], "payments/jwt-gateway");
    let mut nonempty = 0;
    for ids in [&[1, 2, 3, 5][..], &[1, 3, 5][..]] {
        for text in TEXTS {
            for prefer_tests in [false, true] {
                let modules = ranked(rank(&records, ids, text, prefer_tests).0);
                assert!(modules.iter().all(|m| ids.contains(&m.repository_id.get())));
                nonempty += usize::from(modules.len() > 1);
            }
        }
    }
    assert!(nonempty >= 16, "{nonempty}");
    // The name evidence and the test preference change the order.
    let gateway = ranked(rank(&records, &[1, 2, 3, 5], "jwt gateway", false).0);
    assert_eq!(gateway[0], key(5, "src/tokens"));
    let plain = ranked(rank(&records, &[1, 2], "jwt auth", false).0);
    let preferred = ranked(rank(&records, &[1, 2], "jwt auth", true).0);
    assert_ne!(plain[0], key(1, "tests/auth"));
    assert_eq!(preferred[0], key(1, "tests/auth"));
}

#[test]
fn a_meter_stop_is_never_a_shorter_ranking() {
    let records = records_snapshot(None).unwrap();
    let (complete, work) = rank(&records, &[1, 2, 3, 5], "jwt auth handler", false);
    assert!(ranked(complete.clone()).len() > 2);
    for units in 1..work {
        let mut meter = meter(units);
        let ranking = records
            .rank_modules(&scope(&[1, 2, 3, 5]), "jwt auth handler", false, &mut meter)
            .unwrap();
        assert_eq!(ranking, ModuleRanking::Stopped, "{units} units");
        assert!(!meter.summary().complete());
    }
    let mut meter = meter(work);
    let ranking = records
        .rank_modules(&scope(&[1, 2, 3, 5]), "jwt auth handler", false, &mut meter)
        .unwrap();
    assert_eq!(ranking, complete);
}

#[test]
fn an_empty_module_text_ranks_nothing() {
    let records = records_snapshot(None).unwrap();
    assert_eq!(
        rank(&records, &[1, 2, 3, 5], "", false),
        (ModuleRanking::Ranked(vec![]), 0)
    );
    let foreign = ReadScope::new(
        "22222222-2222-4222-8222-222222222222".parse().unwrap(),
        [repo(1)],
    );
    assert!(matches!(
        records.rank_modules(&foreign, "jwt auth", false, &mut meter(1 << 20)),
        Err(DiscoveryError::Invalid(_))
    ));
}

#[test]
fn the_same_records_give_byte_identical_rankings() {
    let first = records_snapshot(None).unwrap();
    let second = records_snapshot(None).unwrap();
    for text in TEXTS {
        for prefer_tests in [false, true] {
            let a = ranked(rank(&first, &[1, 2, 3, 5], text, prefer_tests).0);
            let b = ranked(rank(&second, &[1, 2, 3, 5], text, prefer_tests).0);
            assert_eq!(
                serde_json::to_vec(&a).unwrap(),
                serde_json::to_vec(&b).unwrap()
            );
        }
    }
}

#[test]
fn records_of_another_repository_than_the_build_are_rejected() {
    let (id, name, build, modules) = fixture().remove(0);
    for modules in [modules.clone(), vec![]] {
        let mut from_records =
            SnapshotBuilder::for_records(tenant(), None, &Cancellation::default()).unwrap();
        let records = records(id, name, &modules);
        assert_eq!(records.repository_id(), repo(id));
        assert!(matches!(
            from_records.add_records(BuildPin::from(&content(2, build)), records),
            Err(DiscoveryError::Artifact)
        ));
    }
}

#[test]
fn a_records_snapshot_retains_less_than_its_budget() {
    let shares: Vec<u64> = fixture()
        .into_iter()
        .map(|(_, name, _, modules)| {
            let bytes = serde_json::to_vec(
                &serde_json::json!({ "repository_name": name, "modules": modules }),
            )
            .unwrap();
            module_records_resident_bytes(&bytes).unwrap()
        })
        .collect();
    let budget = module_index_budget(shares.iter().copied());
    assert_eq!(budget, shares.iter().sum::<u64>() + MODULE_INDEX_BASE_BYTES);
    let snapshot = records_snapshot(Some(budget as usize)).unwrap();
    assert!(snapshot.memory_charge_bytes() <= budget);
    assert!(matches!(
        records_snapshot(Some(1)),
        Err(DiscoveryError::IndexLimit)
    ));
    assert_eq!(
        module_index_envelope([(100, 10_000), (5_000, 2_000)]),
        MODULE_INDEX_BUILD_BYTES + MODULE_INDEX_BASE_BYTES + 100 + 3 * 10_000
    );
}

/// Ranks `text` and the text it is cut to with a fresh meter each: the same ranking and work.
fn assert_cut(snapshot: &DiscoverySnapshot, text: &str, cut: &str) -> Vec<ModuleKey> {
    let (whole, whole_work) = rank(snapshot, &[1, 2, 3, 5], text, false);
    let (prefix, prefix_work) = rank(snapshot, &[1, 2, 3, 5], cut, false);
    assert_eq!(whole, prefix);
    assert_eq!(whole_work, prefix_work);
    ranked(whole)
}

#[test]
fn a_text_over_the_limits_ranks_as_the_text_cut_to_them() {
    let records = records_snapshot(None).unwrap();
    // 130 terms: the first 128 are kept and "handler" is not.
    let filler = " zzq".repeat(129);
    let text = format!("jwt{filler} handler");
    let cut = format!("jwt{}", &filler[..4 * 127]);
    let modules = assert_cut(&records, &text, &cut);
    assert!(modules.contains(&key(1, "src/auth")));
    assert!(!modules.contains(&key(2, "src/http")));
    // Over 4,096 bytes: "auth" ends at byte 4,096 and is kept, "handler" is past it.
    let text = format!("jwt{}auth handler", " ".repeat(4096 - 7));
    assert_eq!(text.find("auth").unwrap() + 4, 4096);
    let modules = assert_cut(&records, &text, &text[..4096]);
    assert!(modules.contains(&key(1, "src/auth")));
    assert!(!modules.contains(&key(2, "src/http")));
    // "auth" crosses byte 4,096: the text is cut after "jwt".
    let text = format!("jwt{}auth handler", " ".repeat(4096 - 6));
    assert_cut(&records, &text, "jwt");
    // A text whose first term ends past the byte limit ranks nothing.
    let text = format!("{}handler", " ".repeat(4096));
    assert_eq!(
        rank(&records, &[1, 2, 3, 5], &text, false),
        (ModuleRanking::Ranked(vec![]), 0)
    );
}

#[test]
fn a_stop_before_a_late_candidate_of_the_first_hundred_is_stopped() {
    let mut builder =
        SnapshotBuilder::for_records(tenant(), None, &Cancellation::default()).unwrap();
    let early: Vec<_> = (0..150)
        .map(|i| module(1, &format!("src/m{i:03}"), "alpha", 0))
        .collect();
    builder
        .add_records(
            BuildPin::from(&content(1, 1)),
            records(1, "acme/early", &early),
        )
        .unwrap();
    let mut late = module(2, "late", "alpha", 1000);
    late.identifiers.push(("beta".into(), 5));
    builder
        .add_records(
            BuildPin::from(&content(2, 2)),
            records(2, "acme/late", &[late]),
        )
        .unwrap();
    let snapshot = builder.finish().unwrap();
    let (complete, work) = rank(&snapshot, &[1, 2], "alpha beta", false);
    let complete = ranked(complete);
    assert_eq!(complete.len(), MODULE_DEPTH);
    assert_eq!(complete[0], key(2, "late"));
    // The late module is scored last: every meter that ends before it stops the ranking.
    for units in 1..work {
        let ranking = snapshot
            .rank_modules(&scope(&[1, 2]), "alpha beta", false, &mut meter(units))
            .unwrap();
        assert_eq!(ranking, ModuleRanking::Stopped, "{units} units");
    }
}
