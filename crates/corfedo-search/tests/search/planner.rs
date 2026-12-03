//! The planner against the reference, on the hand-built fixtures and on seeded random corpora
//! with random trees of text, phrase, regex and filter leaves under `AND`, `OR` and `NOT`, with
//! and without files over `max_file_bytes`. In every shard the candidate set holds every file
//! for which the reference finds the tree true and equals those files when the plan says it is
//! exact, and the file evaluator's truth equals the reference's for every file. Trees of
//! match-all, text and language leaves have exact sets and a phrase makes a set inexact. Outside
//! a negation the evaluator stops an `AND` at an unknown child. A text leaf admits every shard of
//! the superindex.
use crate::common::Seed;
use crate::engine::{random_corpus, random_words};
use crate::plan::{QueryPlan, Truth as PlanTruth};
use crate::superindex::{Segment, Superindex};
use crate::support::*;
use corfedo_model::{ExecutionBudget, WorkCancellation, WorkMeter};
use corfedo_query::{SymbolKind, SymbolNameMatcher};
use std::collections::BTreeSet;

fn meter() -> WorkMeter {
    WorkMeter::new(
        ExecutionBudget {
            deadline_ms: 60_000,
            max_work_units: 4 * 1024 * 1024 * 1024,
        },
        WorkCancellation::default(),
    )
    .unwrap()
}

fn reference_truth(value: PlanTruth) -> Truth {
    match value {
        PlanTruth::True => Truth::True,
        PlanTruth::False => Truth::False,
        PlanTruth::Unknown => Truth::Unknown,
    }
}

/// What a comparison covered.
#[derive(Default)]
struct Coverage {
    /// Shards whose candidate set the plan says is exact and that hold a true file.
    exact: usize,
    /// Shards whose candidate set is not exact and holds a file that is not true.
    inexact: usize,
    true_files: usize,
    unknown_files: usize,
}

/// Compares the plan of `query` with the reference over every shard of `fixtures` under
/// `max_file_bytes`; `case` names the corpus and query in failures.
fn compare(
    fixtures: &[Fixture],
    query: &PreparedQuery,
    max_file_bytes: usize,
    case: &str,
    coverage: &mut Coverage,
) {
    let plan = QueryPlan::from_prepared(query.clone()).unwrap();
    for reader in readers(fixtures) {
        let all = files(reader);
        let expected: Vec<Truth> = all
            .iter()
            .map(|f| truth(query, f, max_file_bytes))
            .collect();
        let true_files: BTreeSet<u32> = all
            .iter()
            .zip(&expected)
            .filter(|(_, t)| **t == Truth::True)
            .map(|(f, _)| f.position.file_ordinal)
            .collect();
        let mut context = plan.shard_context(reader);
        let set = plan.candidates(&mut context, &mut meter()).unwrap();
        let candidates: BTreeSet<u32> = set.files.iter().collect();
        assert!(
            candidates.is_superset(&true_files),
            "{case}: candidates {candidates:?} miss a file of {true_files:?}"
        );
        if set.exact {
            assert_eq!(candidates, true_files, "{case}: exact candidates");
            coverage.exact += usize::from(!true_files.is_empty());
        } else {
            coverage.inexact += usize::from(candidates.len() > true_files.len());
        }
        for (file, want) in all.iter().zip(&expected) {
            let ordinal = file.position.file_ordinal;
            // After the shard's candidates, as a search evaluates them, and in a fresh context
            // with and without capture.
            let found = plan
                .file_evaluator(&mut context, ordinal, max_file_bytes, false)
                .truth(&mut meter())
                .unwrap();
            assert_eq!(
                reference_truth(found),
                *want,
                "{case}: truth of {}",
                file.path
            );
            for capture in [false, true] {
                let mut fresh = plan.shard_context(reader);
                let mut evaluator =
                    plan.file_evaluator(&mut fresh, ordinal, max_file_bytes, capture);
                let found = evaluator.truth(&mut meter()).unwrap();
                assert_eq!(
                    reference_truth(found),
                    *want,
                    "{case}: truth of {} in a fresh context, capture {capture}",
                    file.path
                );
            }
            let matched = plan
                .file_evaluator(&mut context, ordinal, max_file_bytes, false)
                .evaluate(&mut meter())
                .unwrap();
            assert_eq!(matched, *want == Truth::True, "{case}: {}", file.path);
            coverage.true_files += usize::from(*want == Truth::True);
            coverage.unknown_files += usize::from(*want == Truth::Unknown);
        }
    }
}

#[test]
fn the_plan_equals_the_reference_on_the_hand_built_fixtures() {
    use crate::evaluator::{caches, handlers, parsers, retries};
    let cases: Vec<(Vec<Fixture>, Vec<SearchAst>)> = vec![
        (
            retries(),
            vec![
                text("retry budget"),
                or(vec![text("budget"), literal_query("is fine")]),
                and(vec![text("retry"), not(text("budget"))]),
                and(vec![text("budget"), literal_query("retry budget")]),
                and(vec![text("retry"), not(literal_query("is fine"))]),
                // A false branch decides the negated `AND` whatever its unknown phrase.
                and(vec![
                    text("retry"),
                    not(and(vec![
                        literal_query("is fine"),
                        or(vec![
                            and(vec![path_regex("^src/"), literal_query("retry")]),
                            and(vec![language("go"), literal_query("fine")]),
                        ]),
                    ])),
                ]),
                regex("retr(y|ies)"),
            ],
        ),
        (
            handlers(),
            vec![
                and(vec![text("handler"), language("go")]),
                and(vec![text("handler"), not(language("go"))]),
                language("go"),
            ],
        ),
        (
            parsers(),
            vec![or(vec![text("parser config"), regex("^empty")])],
        ),
        (
            caches(),
            vec![
                text("token cache"),
                and(vec![text("cache"), not(text("token"))]),
            ],
        ),
    ];
    let mut coverage = Coverage::default();
    for (i, (fixtures, queries)) in cases.iter().enumerate() {
        for (j, ast) in queries.iter().enumerate() {
            for limit in [16, SearchOptions::default().max_file_bytes] {
                compare(
                    fixtures,
                    &prepare(ast.clone()),
                    limit,
                    &format!("fixture {i} query {j} limit {limit}"),
                    &mut coverage,
                );
            }
        }
    }
    assert!(coverage.exact > 0 && coverage.inexact > 0 && coverage.unknown_files > 0);
}

const PHRASES: &[&str] = &[
    "retry", "Retry", "etry", "policy", "Parser", "token", "e_h", "café", "rETRY", "budget",
];
const REGEXES: &[&str] = &[
    "retr(y|ies)",
    "^token",
    "[Pp]arser",
    "cache$",
    "Retry\\w*",
    "t.k",
    "budget\\s",
    "x?",
];
const MODES: &[CaseMode] = &[CaseMode::Auto, CaseMode::No, CaseMode::Yes];

fn mode(seed: &mut Seed) -> CaseMode {
    MODES[seed.next(MODES.len())]
}

fn random_leaf(seed: &mut Seed) -> SearchAst {
    match seed.next(11) {
        0..=2 => text(&random_words(seed)),
        3 => SearchAst::Literal {
            text: seed.pick(PHRASES).into(),
            field: None,
            case_mode: mode(seed),
        },
        4 => SearchAst::Regex {
            pattern: seed.pick(REGEXES).into(),
            field: None,
            case_mode: mode(seed),
        },
        5 => language(seed.pick(&["go", "rs", "md", "GO"])),
        6 => path_regex(seed.pick(&["^src/", "retry", "\\.go$", "^tests/"])),
        7 => SearchAst::Filter(FilterAst::PathContains(
            seed.pick(&["retry", "token", "src/"]).into(),
        )),
        8 => SearchAst::Literal {
            text: seed.pick(&["retry", "cache", "Parser"]).into(),
            field: Some(Field::Filename),
            case_mode: mode(seed),
        },
        9 => SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Contains {
            text: seed.pick(&["Retry", "parse", "cache"]).into(),
            case_mode: mode(seed),
        })),
        _ => SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Class)),
    }
}

/// A random tree of at most `depth` levels of `AND` and `OR`; a negation stands only in an
/// `AND` after a child that is not negated.
pub(crate) fn random_tree(seed: &mut Seed, depth: usize) -> SearchAst {
    if depth == 0 || seed.next(3) == 0 {
        return random_leaf(seed);
    }
    let count = 2 + seed.next(2);
    if seed.next(2) == 0 {
        let mut children = vec![random_tree(seed, depth - 1)];
        for _ in 1..count {
            let child = random_tree(seed, depth - 1);
            children.push(if seed.next(3) == 0 { not(child) } else { child });
        }
        and(children)
    } else {
        or((0..count).map(|_| random_tree(seed, depth - 1)).collect())
    }
}

#[test]
fn the_plan_equals_the_reference_on_random_corpora_and_trees() {
    let mut seed = Seed(0x91a7_7e57);
    let mut coverage = Coverage::default();
    let mut trees = 0;
    for corpus in 0..24 {
        let fixtures = random_corpus(&mut seed);
        // Most random files are longer than the small limit.
        let limit = [24, SearchOptions::default().max_file_bytes][corpus % 2];
        for q in 0..24 {
            let ast = random_tree(&mut seed, 3);
            let Ok(query) = PreparedQuery::new(ast.clone()) else {
                continue;
            };
            compare(
                &fixtures,
                &query,
                limit,
                &format!("corpus {corpus} query {q} limit {limit} {ast:?}"),
                &mut coverage,
            );
            trees += 1;
        }
    }
    assert!(
        trees > 300
            && coverage.exact > 50
            && coverage.inexact > 50
            && coverage.true_files > 1000
            && coverage.unknown_files > 100,
        "{trees} trees, {} exact and {} inexact sets, {} true and {} unknown files",
        coverage.exact,
        coverage.inexact,
        coverage.true_files,
        coverage.unknown_files
    );
}

#[test]
fn a_text_leaf_admits_every_shard() {
    let mut seed = Seed(0x5a1d);
    for _ in 0..8 {
        let fixtures = random_corpus(&mut seed);
        let mut index = Superindex::default();
        let ordinals: Vec<u32> = fixtures
            .iter()
            .map(|f| {
                index
                    .insert(f.reference.id(), Segment::single(f.reader.clone()))
                    .unwrap()
            })
            .collect();
        for ast in [
            text(&random_words(&mut seed)),
            or(vec![
                text(&random_words(&mut seed)),
                literal_query("absentphrase"),
            ]),
            and(vec![
                text(&random_words(&mut seed)),
                not(text(&random_words(&mut seed))),
            ]),
        ] {
            let plan = QueryPlan::new(ast.clone()).unwrap();
            let admitted = plan.candidate_shards(&index, &mut meter()).unwrap();
            for ordinal in &ordinals {
                assert!(admitted.contains(*ordinal), "{ast:?}: shard {ordinal}");
            }
        }
    }
}

/// Repository 4 in two partitions, with language labels that differ in ASCII case. `big.go` is
/// longer than 16 bytes.
fn languages() -> Vec<Fixture> {
    repository(
        4,
        vec![
            vec![
                labelled("src/retry.go", "go", "retry budget\n"),
                labelled("src/retry.rs", "rust", "retry\n"),
                labelled("docs/retry.md", "Go", "notes\n"),
            ],
            vec![
                labelled("src/cache.go", "go", "cache\n"),
                labelled("big.go", "go", "retry is longer than the limit\n"),
            ],
        ],
    )
}

#[test]
fn trees_of_match_all_text_and_language_leaves_are_exact_and_a_phrase_is_not() {
    let fixtures = languages();
    let cases = [
        (SearchAst::MatchAll, true),
        (and(vec![text("retry"), not(SearchAst::MatchAll)]), true),
        (text("retry budget"), true),
        (
            and(vec![
                text("retry"),
                not(or(vec![
                    text("budget"),
                    and(vec![text("cache"), text("notes")]),
                ])),
            ]),
            true,
        ),
        (and(vec![text("retry"), language("go")]), true),
        (and(vec![text("retry"), not(language("go"))]), true),
        (and(vec![text("retry"), literal_query("budget")]), false),
    ];
    let mut coverage = Coverage::default();
    for (i, (ast, exact)) in cases.iter().enumerate() {
        let query = prepare(ast.clone());
        let plan = QueryPlan::from_prepared(query.clone()).unwrap();
        for reader in readers(&fixtures) {
            let mut context = plan.shard_context(reader);
            let set = plan.candidates(&mut context, &mut meter()).unwrap();
            assert_eq!(set.exact, *exact, "case {i}: exactness of {ast:?}");
        }
        compare(&fixtures, &query, 16, &format!("case {i}"), &mut coverage);
    }
    assert!(coverage.exact >= 8 && coverage.unknown_files > 0);
}

#[test]
fn outside_a_negation_an_and_stops_at_an_unknown_child() {
    let fixtures = repository(5, vec![vec![file("big.rs", "retry budget aaa\n")]]);
    let reader = &*fixtures[0].reader;
    let first = or(vec![literal_query("aaa"), literal_query("bbb")]);
    let tree = and(vec![
        first.clone(),
        or(vec![literal_query("zzz"), text("retry budget")]),
    ]);
    // The content leaves are unknown for a file longer than 8 bytes; the text leaf is true.
    let units = |ast: &SearchAst, decide: bool| {
        let plan = QueryPlan::new(ast.clone()).unwrap();
        let mut context = plan.shard_context(reader);
        let mut evaluator = plan.file_evaluator(&mut context, 0, 8, false);
        let mut work = meter();
        if decide {
            assert_eq!(evaluator.truth(&mut work), Some(PlanTruth::Unknown));
        } else {
            assert_eq!(evaluator.evaluate(&mut work), Some(false));
        }
        work.summary().work_units
    };
    // One unit for the `AND` beyond its first child, which it stops at.
    assert_eq!(units(&tree, false), units(&first, false) + 1);
    assert!(units(&tree, true) > units(&tree, false));
}

/// One shard of one file declaring `retry` three times and `metry` 200 times. Of the trigram
/// lists of the symbol names, `ret` holds three symbols and is a list of varints, `met` holds 200
/// of the 203 and `etr` and `try` all of them, which are bitmaps.
fn walked_names() -> Vec<Fixture> {
    let mut input = file("src/names.rs", &format!("{}\n", "x".repeat(203)));
    let end = input.content.len() as u32;
    let names = std::iter::repeat_n("retry", 3).chain(std::iter::repeat_n("metry", 200));
    for (start, name) in names.enumerate() {
        let declared = crate::common::symbol(&input, name, SymbolType::Function, start as u32, end);
        input.symbols.push(declared);
    }
    repository(8, vec![vec![input]])
}

#[test]
fn an_ordinal_walk_spends_its_seed_and_seeks_and_ends_within_its_exact_work() {
    use crate::plan::postings::conjunction_each;
    let fixtures = walked_names();
    let index = fixtures[0].reader.symbol_postings();
    let list = |gram: &[u8]| {
        index
            .lookup(corfedo_shard::grams::trigram_key(gram[0], gram[1], gram[2]))
            .unwrap()
    };
    assert!(matches!(
        list(b"ret"),
        corfedo_shard::PostingList::Varint { count: 3, .. }
    ));
    for gram in [b"met", b"etr", b"try"] {
        assert!(matches!(
            list(gram),
            corfedo_shard::PostingList::Bitmap { .. }
        ));
    }
    for (name, seed) in [("retry", 3u64), ("metry", 200)] {
        let mut keys: Vec<u32> = corfedo_shard::grams::trigram_keys(name.as_bytes()).collect();
        keys.sort_unstable();
        let walk = |work: &mut WorkMeter| {
            let mut found = 0u64;
            conjunction_each(index, &keys, work, |_, _| {
                found += 1;
                Some(())
            })
            .map(|()| found)
        };
        // The cursors and lookups of three keys and their sort, then one unit per seed ordinal
        // and one per seek of the two bitmaps, which hold every seed ordinal.
        let units = std::mem::size_of::<corfedo_shard::Cursor<'_>>() as u64 * 3
            + 3 * index.lookup_cost()
            + 3 * 2
            + seed * 3;
        let mut work = meter();
        assert_eq!(walk(&mut work), Some(seed), "{name}");
        assert_eq!(work.summary().work_units, units, "{name}");
        let exact = |max_work_units| {
            WorkMeter::new(
                ExecutionBudget {
                    deadline_ms: 60_000,
                    max_work_units,
                },
                WorkCancellation::default(),
            )
            .unwrap()
        };
        // Every list but the seed is a bitmap, whose seek reserves the one word it reads, so the
        // walk completes within its exact work.
        let mut work = exact(units);
        assert_eq!(walk(&mut work), Some(seed), "{name}: within its exact work");
        assert!(work.summary().complete(), "{name}");
        let mut work = exact(units - 1);
        assert_eq!(walk(&mut work), None, "{name}: one unit short");
    }
}

#[test]
fn a_seek_reserves_a_chunk_not_the_rest_of_a_long_list() {
    use crate::plan::postings::{SEEK_CHUNK, conjunction_each};
    // Symbols 0, 1 and 2 are `retry`; every tenth later one is `metry` among `zzzzz`, so `etr`
    // and `try` are lists of 1,003 varints over 10,002 symbols, and `ret`, the seed, holds three.
    let count = 10_002;
    let mut input = file("src/names.rs", &format!("{}\n", "x".repeat(count)));
    let end = input.content.len() as u32;
    for start in 0..count {
        let name = match start {
            0..=2 => "retry",
            s if s % 10 == 0 => "metry",
            _ => "zzzzz",
        };
        let declared = crate::common::symbol(&input, name, SymbolType::Function, start as u32, end);
        input.symbols.push(declared);
    }
    let fixtures = repository(9, vec![vec![input]]);
    let index = fixtures[0].reader.symbol_postings();
    let list = |gram: &[u8]| {
        index
            .lookup(corfedo_shard::grams::trigram_key(gram[0], gram[1], gram[2]))
            .unwrap()
    };
    assert!(matches!(
        list(b"ret"),
        corfedo_shard::PostingList::Varint { count: 3, .. }
    ));
    for gram in [b"etr", b"try"] {
        assert!(matches!(
            list(gram),
            corfedo_shard::PostingList::Varint { count: 1003, .. }
        ));
    }
    let mut keys: Vec<u32> = corfedo_shard::grams::trigram_keys(b"retry").collect();
    keys.sort_unstable();
    let walk = |work: &mut WorkMeter| {
        let mut found = 0;
        conjunction_each(index, &keys, work, |_, _| {
            found += 1;
            Some(())
        })
        .map(|()| found)
    };
    // The cursors and lookups of three keys and their sort, three seed ordinals, and per seed
    // ordinal one value decoded in each of the two long lists.
    let units = std::mem::size_of::<corfedo_shard::Cursor<'_>>() as u64 * 3
        + 3 * index.lookup_cost()
        + 3 * 2
        + 3
        + 3 * 2;
    let mut work = meter();
    assert_eq!(walk(&mut work), Some(3));
    assert_eq!(work.summary().work_units, units);
    // A seek reserves at most a chunk, far less than the 1,000 values left in each long list, so
    // a budget less than a chunk above the work completes it and spends only the work.
    let mut work = WorkMeter::new(
        ExecutionBudget {
            deadline_ms: 60_000,
            max_work_units: units + SEEK_CHUNK - 1,
        },
        WorkCancellation::default(),
    )
    .unwrap();
    const { assert!(SEEK_CHUNK < 1000) };
    assert_eq!(walk(&mut work), Some(3));
    assert_eq!(work.summary().work_units, units);
    assert!(work.summary().complete());
}
