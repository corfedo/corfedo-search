//! A module ranking across nodes: each node's statistics of its pinned builds, summed, its
//! candidates scored with the sum, and the cut of all candidates give the modules and scores of
//! one node that holds every pinned build, whatever other builds the nodes hold. Statistics and
//! candidates stop or answer in full under any budget, and forged statistics parts are invalid.
mod common;
use common::*;
use corfedo_discovery::{index::DiscoverySnapshot, *};
use corfedo_model::WorkMeter;

const WORDS: &[&str] = &[
    "parser", "retry", "budget", "token", "cache", "router", "stream", "codec", "lexer", "pool",
];

/// Repositories 1 to 8 with 40 modules each; repositories 7 and 8 repeat repository 6's modules
/// so their modules tie with its modules. Names put repository 1's leaf and repository 2's
/// organization in one namespace.
fn corpus() -> Vec<(u64, String, Vec<corfedo_module_extract::ModuleMetadata>)> {
    let names = [
        "acme/parser",
        "acme/tools",
        "beta/retry",
        "gamma/cache",
        "parser/router",
        "delta/stream",
        "delta/stream-copy",
        "omega/stream-twin",
    ];
    let mut seed = 7u64;
    let mut next = move |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut out = vec![];
    for (i, name) in names.iter().enumerate() {
        let id = i as u64 + 1;
        let source = if id >= 7 { 6 } else { id };
        let modules = (0..40)
            .map(|k| {
                let mut m = module(
                    id,
                    &format!("src/m{k:02}"),
                    WORDS[(k + source as usize) % 10],
                    0,
                );
                m.identifiers = (0..1 + (k * 7 + source as usize) % 4)
                    .map(|j| {
                        (
                            WORDS[(k * 3 + j * 5 + source as usize) % 10].into(),
                            1 + (j as u32 + k as u32) % 5,
                        )
                    })
                    .collect();
                m.quality_millis = ((k * 37 + source as usize * 11) % 1000) as u32;
                if k % 9 == 0 {
                    m.category = "tests".into();
                }
                m
            })
            .collect();
        out.push((id, name.to_string(), modules));
    }
    // Draw from the generator so repositories differ beyond their sources.
    let _ = next(1);
    out
}

/// An index of the corpus repositories `ids`, compacted into one segment when `compact`.
fn node(ids: &[u64], compact: bool) -> DiscoverySnapshot {
    let index = snapshot(
        corpus()
            .into_iter()
            .filter(|(id, _, _)| ids.contains(id))
            .map(|(id, name, modules)| repository(id, &name, id as u128, modules))
            .collect(),
    );
    if compact { compacted(&index) } else { index }
}

fn pinned<'s>(index: &'s DiscoverySnapshot, ids: &[u64]) -> PinnedBuilds<'s> {
    index.pinned(tenant(), &pins(index, ids)).unwrap()
}

/// The ranking of `text` across `nodes`, each with the repositories whose chosen builds it pins,
/// with the bits of the scores.
fn across(nodes: &[(&DiscoverySnapshot, &[u64])], text: &str) -> Vec<(ModuleKey, u32)> {
    let query = ModuleQuery::new(text, text.contains("test"));
    let mut sum = ModuleStatistics::empty(&query);
    for (index, ids) in nodes {
        let part = pinned(index, ids)
            .statistics(&query, &mut meter(1 << 30))
            .unwrap();
        sum.add(&part).unwrap();
    }
    let mut candidates = vec![];
    for (index, ids) in nodes {
        let mine = pinned(index, ids)
            .candidates(&query, &sum, &mut meter(1 << 30))
            .unwrap()
            .unwrap();
        assert!(mine.len() <= MODULE_DEPTH);
        candidates.extend(mine);
    }
    exact(&cut_modules(candidates))
}

/// The ranking of `text` by one node that pins the chosen builds of `ids`, in one pass.
fn alone(index: &DiscoverySnapshot, ids: &[u64], text: &str) -> Vec<(ModuleKey, u32)> {
    let query = ModuleQuery::new(text, text.contains("test"));
    scored(pinned(index, ids).rank(&query, &mut meter(1 << 30)))
}

const TEXTS: &[&str] = &[
    "parser",
    "acme parser",
    "acme tools retry",
    "stream codec pool",
    "parser router lexer",
    "token cache budget test",
    "delta stream",
];

#[test]
fn one_node_ranks_in_one_pass_as_in_rounds() {
    let all = [1, 2, 3, 4, 5, 6, 7, 8];
    for compact in [false, true] {
        let index = node(&all, compact);
        for ids in [&all[..], &[1, 2, 5], &[7]] {
            for text in TEXTS {
                assert_eq!(
                    alone(&index, ids, text),
                    across(&[(&index, ids)], text),
                    "{ids:?} {text}"
                );
            }
        }
    }
}

#[test]
fn rounds_across_nodes_give_the_one_node_ranking() {
    let all = [1, 2, 3, 4, 5, 6, 7, 8];
    let splits: &[&[&[u64]]] = &[
        &[&[1, 3, 5, 7], &[2, 4, 6, 8]],
        &[&[1], &[2, 3], &[4, 5, 6, 7, 8]],
        &[&[1, 2, 3, 4, 5, 6, 7], &[8]],
    ];
    for compact in [false, true] {
        let single = node(&all, compact);
        for split in splits {
            let nodes: Vec<DiscoverySnapshot> =
                split.iter().map(|ids| node(ids, compact)).collect();
            let parts: Vec<(&DiscoverySnapshot, &[u64])> = nodes
                .iter()
                .zip(split.iter())
                .map(|(n, ids)| (n, *ids))
                .collect();
            for text in TEXTS {
                let want = alone(&single, &all, text);
                assert!(!want.is_empty(), "{text}");
                assert_eq!(across(&parts, text), want, "{split:?} {text}");
            }
        }
    }
}

#[test]
fn other_builds_on_a_node_change_nothing() {
    let all = [1, 2, 3, 4, 5, 6, 7, 8];
    let single = node(&all, true);
    // The first node also holds repositories 5 to 8, which the second node answers for.
    let wide = node(&[1, 2, 3, 4, 5, 6, 7, 8], true);
    let rest = node(&[5, 6, 7, 8], false);
    for text in TEXTS {
        let want = alone(&single, &all, text);
        assert_eq!(
            across(&[(&wide, &[1, 2, 3, 4]), (&rest, &[5, 6, 7, 8])], text),
            want,
            "{text}"
        );
        // Request statistics of a part of a merged segment are those of an index of the part.
        for ids in [&[1][..], &[2, 5], &[1, 2, 3, 4, 5, 6]] {
            assert_eq!(
                alone(&wide, ids, text),
                alone(&node(ids, false), ids, text),
                "{ids:?} {text}"
            );
        }
    }
}

#[test]
fn the_name_rule_applies_over_every_node() {
    // "acme parser" names acme/parser by its leaf, which leaves out acme/tools (organization
    // only) of the same namespace; the node that holds acme/tools alone sees no leaf match.
    let a = node(&[1], true);
    let b = node(&[2], true);
    let query = ModuleQuery::new("acme parser", false);
    let part = |n: &DiscoverySnapshot, id: u64| {
        pinned(n, &[id])
            .statistics(&query, &mut meter(1 << 30))
            .unwrap()
    };
    let (part_a, part_b) = (part(&a, 1), part(&b, 2));
    assert_eq!(part_b.names.len(), 1);
    assert!(!part_b.names[0].leaf && part_a.names[0].leaf);
    assert_eq!(
        across(&[(&a, &[1]), (&b, &[2])], "acme parser"),
        alone(&node(&[1, 2], true), &[1, 2], "acme parser")
    );
    // With the leaf match of the other node, acme/tools's modules score lower than with its own
    // name matches alone.
    let mut sum = ModuleStatistics::empty(&query);
    sum.add(&part_a).unwrap();
    sum.add(&part_b).unwrap();
    let mut own_names = sum.clone();
    own_names.names = part_b.names.clone();
    let best = |s: &ModuleStatistics| {
        pinned(&b, &[2])
            .candidates(&query, s, &mut meter(1 << 30))
            .unwrap()
            .unwrap()[0]
            .score
    };
    assert!(best(&sum) < best(&own_names));
}

/// The sum of parts is what adding them one at a time in order gives, also its error when a part
/// is rejected: invalid, naming a repository an earlier part names, or overflowing the sum,
/// whichever part comes first and, within a part, in that order.
#[test]
fn a_sum_of_parts_is_their_addition_in_order() {
    let query = ModuleQuery::new("acme parser", false);
    let mut seed = 11u64;
    let mut next = move |n: u64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let mut outcomes = std::collections::BTreeSet::new();
    for case in 0..2000 {
        let parts: Vec<ModuleStatistics> = (0..1 + next(6))
            .map(|_| {
                let mut part = ModuleStatistics {
                    modules: 100,
                    field_tokens: [1000; 4],
                    document_frequencies: vec![[1, 0, 2, 0], [0, 3, 0, 1]],
                    names: (1..=24)
                        .filter(|_| next(4) == 0)
                        .map(|id| NameMatch {
                            repository_id: repo(id),
                            namespace: "acme".into(),
                            leaf: id % 2 == 0,
                            covered: 1 + (id % 2) as u32,
                        })
                        .collect(),
                };
                match next(16) {
                    0 => part.modules = u64::MAX / 2,
                    1 => part.field_tokens[2] = u64::MAX / 2,
                    2 => part.document_frequencies[1][1] = 101,
                    3 if !part.names.is_empty() => part.names[0].covered = 0,
                    4 => part.names.reverse(),
                    _ => {}
                }
                part
            })
            .collect();
        let mut added = ModuleStatistics::empty(&query);
        let one_by_one = (parts.iter())
            .try_for_each(|part| added.add(part))
            .map(|()| added);
        let summed = ModuleStatistics::sum(&query, parts.clone());
        assert_eq!(
            format!("{summed:?}"),
            format!("{one_by_one:?}"),
            "{case}: {parts:?}"
        );
        outcomes.insert(match one_by_one {
            Ok(_) => "",
            Err(DiscoveryError::Invalid(reason)) => reason,
            Err(error) => panic!("{error}"),
        });
    }
    assert_eq!(
        outcomes.into_iter().collect::<Vec<_>>(),
        [
            "",
            "module statistics",
            "module statistics names",
            "module statistics sum"
        ]
    );
}

#[test]
fn statistics_of_another_query_are_invalid() {
    let index = node(&[1, 2], true);
    let one = ModuleQuery::new("parser", false);
    let two = ModuleQuery::new("parser retry", false);
    let part = pinned(&index, &[1, 2])
        .statistics(&one, &mut meter(1 << 30))
        .unwrap();
    assert!(
        pinned(&index, &[1, 2])
            .candidates(&two, &part, &mut meter(1 << 30))
            .is_err()
    );
    let mut sum = ModuleStatistics::empty(&one);
    sum.add(&part).unwrap();
    assert!(
        sum.add(
            &pinned(&index, &[1])
                .statistics(&two, &mut meter(1 << 30))
                .unwrap()
        )
        .is_err()
    );
}

/// The work of `step` without a limit; under every budget below it `step` stops, and under that
/// budget it returns the result it returns without a limit. A budget of no units is invalid.
fn under_every_budget<T: PartialEq + std::fmt::Debug>(
    case: &str,
    step: impl Fn(&mut WorkMeter) -> Option<T>,
) -> u64 {
    let mut unbounded = meter(1 << 30);
    let full = step(&mut unbounded).expect("an unbounded step");
    let work = unbounded.summary().work_units;
    for units in 1..=work {
        let result = step(&mut meter(units));
        if units < work {
            assert_eq!(result, None, "{case}: {units} of {work} units");
        } else {
            assert_eq!(result.as_ref(), Some(&full), "{case}: {units} units");
        }
    }
    work
}

#[test]
fn statistics_and_candidates_stop_or_answer_in_full_under_every_budget() {
    let all = [1, 2, 3, 4, 5, 6, 7, 8];
    for compact in [false, true] {
        let index = node(&all, compact);
        // In the compacted index, repositories 1, 2 and 5 share a segment with builds that are
        // not pinned.
        for ids in [&all[..], &[1, 2, 5]] {
            let pinned = pinned(&index, ids);
            for text in [
                "acme parser",
                "stream codec pool",
                "token cache budget test",
            ] {
                let case = format!("compact {compact}, {ids:?} {text}");
                let query = ModuleQuery::new(text, text.contains("test"));
                let statistics = pinned.statistics(&query, &mut meter(1 << 30)).unwrap();
                assert!(
                    text != "acme parser" || !statistics.names.is_empty(),
                    "{case}"
                );
                under_every_budget(&case, |m| pinned.statistics(&query, m));
                under_every_budget(&case, |m| {
                    let candidates = pinned.candidates(&query, &statistics, m).unwrap();
                    candidates.map(|c| {
                        assert!(!c.is_empty(), "{case}");
                        exact(&c)
                    })
                });
            }
        }
    }
}

#[test]
fn forged_statistics_parts_are_invalid() {
    let index = node(&[1, 2], true);
    let pinned = pinned(&index, &[1, 2]);
    // Two terms that name acme/parser by its leaf and acme/tools by its organization.
    let query = ModuleQuery::new("acme parser", false);
    assert_eq!(query.terms().len(), 2);
    let part = pinned.statistics(&query, &mut meter(1 << 30)).unwrap();
    assert_eq!(part.names.len(), 2);
    let invalid = |r: Result<(), DiscoveryError>| matches!(r, Err(DiscoveryError::Invalid(_)));

    // A sum that would overflow is invalid and stays as it was.
    let mut modules = part.clone();
    modules.modules = u64::MAX;
    let mut tokens = part.clone();
    tokens.field_tokens.fill(u64::MAX);
    for forged in [modules, tokens] {
        let mut sum = ModuleStatistics::empty(&query);
        sum.add(&forged).unwrap();
        let before = sum.clone();
        assert!(invalid(sum.add(&forged)), "{forged:?}");
        assert!(invalid(sum.add(&part)), "{forged:?}");
        assert_eq!(sum, before);
    }

    // Every part has the query's term count, the first one too.
    let empty_part = ModuleStatistics {
        modules: 1000,
        ..ModuleStatistics::default()
    };
    let mut sum = ModuleStatistics::empty(&query);
    assert!(invalid(sum.add(&empty_part)));
    sum.add(&part).unwrap();
    assert_eq!(sum.modules, part.modules);
    let three = pinned
        .statistics(
            &ModuleQuery::new("acme parser retry", false),
            &mut meter(1 << 30),
        )
        .unwrap();
    assert!(invalid(sum.add(&three)));
    assert_eq!(sum.modules, part.modules);
    let mut unsized_sum = ModuleStatistics::default();
    assert!(invalid(unsized_sum.add(&part)));
    assert_eq!(unsized_sum, ModuleStatistics::default());
    assert!(
        pinned
            .candidates(&query, &unsized_sum, &mut meter(1 << 30))
            .is_err()
    );

    // A document frequency over the module count is invalid in a part and in a sum.
    let mut over = part.clone();
    over.document_frequencies[1][0] = over.modules + 1;
    let mut sum = ModuleStatistics::empty(&query);
    assert!(invalid(sum.add(&over)));
    assert!(
        pinned
            .candidates(&query, &over, &mut meter(1 << 30))
            .is_err()
    );
    let mut no_modules = part.clone();
    no_modules.modules = 0;
    assert!(
        pinned
            .candidates(&query, &no_modules, &mut meter(1 << 30))
            .is_err()
    );

    // A document frequency over its field's token sum is invalid in a part and in a sum: a
    // module holds a term in a field at least once.
    let field = (0..4)
        .find(|f| part.document_frequencies[0][*f] > 0)
        .unwrap();
    let most = (part.document_frequencies.iter())
        .map(|df| df[field])
        .max()
        .unwrap();
    let mut thin = part.clone();
    thin.field_tokens[field] = most - 1;
    assert!(invalid(ModuleStatistics::empty(&query).add(&thin)));
    assert!(invalid(thin.validate(2)));
    assert!(
        pinned
            .candidates(&query, &thin, &mut meter(1 << 30))
            .is_err()
    );
    thin.field_tokens[field] += 1;
    assert!(ModuleStatistics::empty(&query).add(&thin).is_ok());
    let mut empty_field = part.clone();
    empty_field.field_tokens[field] = 0;
    assert!(
        pinned
            .candidates(&query, &empty_field, &mut meter(1 << 30))
            .is_err()
    );

    // A name match covers at least one and at most every term of the query, in a part and in a
    // sum.
    for covered in [0, 3, u32::MAX] {
        let mut forged = part.clone();
        forged.names[0].covered = covered;
        let mut sum = ModuleStatistics::empty(&query);
        assert!(invalid(sum.add(&forged)), "{covered}");
        assert_eq!(sum, ModuleStatistics::empty(&query));
        assert!(
            matches!(
                pinned.candidates(&query, &forged, &mut meter(1 << 30)),
                Err(DiscoveryError::Invalid(_))
            ),
            "{covered}"
        );
    }
    // Name matches are in strictly ascending repository order, in a part and in a sum, and a
    // part names no repository the sum names.
    let mut reversed = part.clone();
    reversed.names.reverse();
    let mut twice = part.clone();
    twice.names[1] = twice.names[0].clone();
    for forged in [reversed, twice] {
        assert!(invalid(ModuleStatistics::empty(&query).add(&forged)));
        assert!(
            pinned
                .candidates(&query, &forged, &mut meter(1 << 30))
                .is_err()
        );
    }
    let mut sum = ModuleStatistics::empty(&query);
    sum.add(&part).unwrap();
    let mut other = part.clone();
    other.names.truncate(1);
    let before = sum.clone();
    assert!(invalid(sum.add(&other)));
    assert_eq!(sum, before);
    other.names.clear();
    sum.add(&other).unwrap();
    for covered in [1, 2] {
        let mut sum = part.clone();
        sum.names[0].covered = covered;
        let candidates = pinned.candidates(&query, &sum, &mut meter(1 << 30));
        assert!(candidates.unwrap().is_some_and(|c| !c.is_empty()));
    }
}
