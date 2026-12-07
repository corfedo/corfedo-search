//! The builds a module ranking reads: the loaded builds a search pins, whether they are chosen
//! or not, and no other; a pinned build that is not loaded is missing. Ranking on one node looks
//! each term up and reads each list once.
mod common;
use common::*;
use corfedo_discovery::{index::DiscoverySnapshot, *};
use corfedo_model::*;
use corfedo_module_extract::ModuleMetadata;
use corfedo_shard::ShardReader;
use std::sync::Arc;

fn pin(id: u64, build: u128) -> BuildPin {
    BuildPin::from(&content(id, build))
}

fn modules(id: u64, words: &[&str]) -> Vec<ModuleMetadata> {
    (words.iter().enumerate())
        .map(|(k, w)| module(id, &format!("src/m{k}"), w, 100 * k as u32))
        .collect()
}

/// Partition 0s: build 10 of repository 1, named acme/parser; build 11 of repository 1 with
/// other modules, named acme/lexer; build 20 of repository 2.
fn readers() -> [Arc<ShardReader>; 3] {
    [
        partition_zero(
            1,
            10,
            "acme/parser",
            &modules(1, &["parser", "token", "cache", "parser"]),
        ),
        partition_zero(
            1,
            11,
            "acme/lexer",
            &modules(1, &["lexer", "parser", "token", "lexer", "stream"]),
        ),
        partition_zero(
            2,
            20,
            "beta/stream",
            &modules(2, &["parser", "lexer", "stream", "cache"]),
        ),
    ]
}

const TEXTS: [&str; 6] = [
    "parser",
    "lexer",
    "acme parser token",
    "acme lexer",
    "stream parser lexer",
    "beta stream cache",
];

#[test]
fn a_pinned_build_whose_partition_zero_is_not_loaded_is_missing() {
    let [a, _, c] = readers();
    let index = loaded(&[(1, a), (1, c.clone())]);
    assert!(index.pinned(tenant(), &[pin(2, 20), pin(1, 10)]).is_ok());
    for pins in [
        vec![pin(1, 11), pin(2, 20)],
        vec![pin(1, 10), pin(3, 30)],
        vec![pin(2, 21)],
    ] {
        assert!(
            matches!(
                index.pinned(tenant(), &pins),
                Err(DiscoveryError::MissingBuilds)
            ),
            "{pins:?}"
        );
    }
    let removed = index.update(&[c.reference().id()], &[], vec![]).unwrap();
    assert!(matches!(
        removed.pinned(tenant(), &[pin(1, 10), pin(2, 20)]),
        Err(DiscoveryError::MissingBuilds)
    ));
    assert!(matches!(
        index.pinned(tenant(), &[pin(1, 10), pin(1, 11)]),
        Err(DiscoveryError::Invalid(_))
    ));
}

#[test]
fn pins_in_any_order_rank_alike_with_the_same_work() {
    // Repositories 1 to 8 with two builds each, builds 10·id and 10·id + 1.
    let words = ["parser", "token", "stream", "lexer"];
    let readers: Vec<_> = (1..=8u64)
        .flat_map(|id| {
            let (name, modules) = (
                format!("acme/r{id}"),
                modules(id, &words[..=(id % 4) as usize]),
            );
            [0, 1].map(|b| {
                (
                    1,
                    partition_zero(id, u128::from(id) * 10 + b, &name, &modules),
                )
            })
        })
        .collect();
    let all = loaded(&readers);
    let ascending = [pin(1, 10), pin(3, 31), pin(4, 40), pin(8, 81)];
    let mut unordered = ascending;
    unordered.swap(0, 2);
    for index in [all.clone(), compacted(&all)] {
        let run = |pins: &[BuildPin], query: &ModuleQuery| {
            let pinned = index.pinned(tenant(), pins).unwrap();
            let mut one = meter(1 << 30);
            let ranking = scored(pinned.rank(query, &mut one));
            let mut rounds = meter(1 << 30);
            let statistics = pinned.statistics(query, &mut rounds).unwrap();
            let candidates = pinned.candidates(query, &statistics, &mut rounds);
            let candidates = exact(&candidates.unwrap().unwrap());
            let work = (one.summary().work_units, rounds.summary().work_units);
            (ranking, statistics, candidates, work)
        };
        for text in ["parser", "acme stream token", "lexer parser"] {
            let query = ModuleQuery::new(text, false);
            assert_eq!(run(&ascending, &query), run(&unordered, &query), "{text}");
        }
    }
}

#[test]
fn a_loaded_build_that_is_not_chosen_ranks_as_pinned() {
    let [a, b, c] = readers();
    // Build 11 has the greater assignment revision: it is repository 1's chosen build.
    let all = loaded(&[(1, a.clone()), (2, b.clone()), (1, c.clone())]);
    for index in [all.clone(), compacted(&all)] {
        assert_eq!(index.builds(), [pin(1, 11), pin(2, 20)]);
        for (pins, alone) in [
            (
                vec![pin(1, 10), pin(2, 20)],
                loaded(&[(1, a.clone()), (1, c.clone())]),
            ),
            (
                vec![pin(1, 11), pin(2, 20)],
                loaded(&[(1, b.clone()), (1, c.clone())]),
            ),
            (vec![pin(1, 10)], loaded(&[(1, a.clone())])),
        ] {
            let mine = index.pinned(tenant(), &pins).unwrap();
            let theirs = alone.pinned(tenant(), &pins).unwrap();
            for text in TEXTS {
                for prefer_tests in [false, true] {
                    let query = ModuleQuery::new(text, prefer_tests);
                    assert_eq!(
                        mine.statistics(&query, &mut meter(1 << 30)),
                        theirs.statistics(&query, &mut meter(1 << 30)),
                        "{pins:?} {text}"
                    );
                    let ranking = scored(mine.rank(&query, &mut meter(1 << 30)));
                    assert_eq!(
                        ranking,
                        scored(theirs.rank(&query, &mut meter(1 << 30))),
                        "{pins:?} {text}"
                    );
                }
            }
        }
    }
    // The pinned build's name and modules are ranked: build 10 is named by `parser` and has no
    // `stream` module, build 11 is named by `lexer` and has one.
    let names = |pins: &[BuildPin], text: &str| {
        let pinned = all.pinned(tenant(), pins).unwrap();
        let query = ModuleQuery::new(text, false);
        let statistics = pinned.statistics(&query, &mut meter(1 << 30)).unwrap();
        (statistics.names.iter())
            .map(|m| (m.repository_id.get(), m.leaf))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&[pin(1, 10)], "parser"), [(1, true)]);
    assert_eq!(names(&[pin(1, 10)], "lexer"), []);
    assert_eq!(names(&[pin(1, 11)], "lexer"), [(1, true)]);
    let stream = |pins: &[BuildPin]| {
        let pinned = all.pinned(tenant(), pins).unwrap();
        ranked(pinned.rank(&ModuleQuery::new("stream", false), &mut meter(1 << 30)))
    };
    assert_eq!(stream(&[pin(1, 10)]), []);
    assert_eq!(stream(&[pin(1, 11)]), [key(1, "src/m4")]);
}

/// The work of ranking `text` over `pins` in one pass, and the work of the rounds on one node,
/// its statistics and candidates, less the candidates of `absent`, a text of as many terms that
/// no build holds, whose work is that of looking the terms up in each segment.
fn work(index: &DiscoverySnapshot, pins: &[BuildPin], text: &str, absent: &str) -> (u64, u64) {
    let pinned = index.pinned(tenant(), pins).unwrap();
    let query = ModuleQuery::new(text, false);
    let mut one = meter(1 << 30);
    assert!(!ranked(pinned.rank(&query, &mut one)).is_empty());
    let mut rounds = meter(1 << 30);
    let statistics = pinned.statistics(&query, &mut rounds).unwrap();
    pinned
        .candidates(&query, &statistics, &mut rounds)
        .unwrap()
        .unwrap();
    let absent = ModuleQuery::new(absent, false);
    assert_eq!(absent.terms().len(), query.terms().len());
    let statistics = pinned.statistics(&absent, &mut meter(1 << 30)).unwrap();
    let mut lookups = meter(1 << 30);
    let candidates = pinned
        .candidates(&absent, &statistics, &mut lookups)
        .unwrap()
        .unwrap();
    assert!(candidates.is_empty());
    (
        one.summary().work_units,
        rounds.summary().work_units - lookups.summary().work_units,
    )
}

#[test]
fn ranking_on_one_node_looks_each_term_up_and_reads_each_list_once() {
    let [a, b, c] = readers();
    let (text, absent) = ("parser token stream", "zzqa zzqb zzqc");
    // Where every build of a segment is pinned, the rounds look the terms up twice and read the
    // lists and the name matches once: one pass spends that work less one lookup of each term
    // in each segment. The text names both pinned repositories.
    let separate = loaded(&[(1, a.clone()), (1, c.clone())]);
    let pinned = separate
        .pinned(tenant(), &[pin(1, 10), pin(2, 20)])
        .unwrap();
    let query = ModuleQuery::new(text, false);
    let statistics = pinned.statistics(&query, &mut meter(1 << 30)).unwrap();
    assert_eq!(statistics.names.len(), 2);
    for index in [separate.clone(), compacted(&separate)] {
        let (one, rounds) = work(&index, &[pin(1, 10), pin(2, 20)], text, absent);
        assert_eq!(one, rounds);
    }
    // In a segment with a build that is not pinned, the rounds also look the terms up in the
    // pinned builds' own indexes or count the segment's postings twice.
    let mixed = compacted(&loaded(&[(1, a), (2, b), (1, c)]));
    for pins in [&[pin(1, 10), pin(2, 20)][..], &[pin(1, 11)], &[pin(2, 20)]] {
        let (one, rounds) = work(&mixed, pins, text, absent);
        assert!(one < rounds, "{pins:?}: {one} against {rounds}");
    }
}
