mod common;
use common::reference::substring_oracle as oracle;
use common::*;
use corfedo_query::*;
use corfedo_search::*;
use oracle::*;
use std::collections::{BTreeMap, BTreeSet};
struct Seed(u64);
impl Seed {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as usize % n
    }
}

fn leaf(seed: &mut Seed, inventory: &[OracleFile]) -> SearchAst {
    let case_mode = [CaseMode::Auto, CaseMode::Yes, CaseMode::No][seed.next(3)];
    let source = &inventory[seed.next(inventory.len())].content;
    let offsets: Vec<_> = source
        .char_indices()
        .map(|(i, _)| i)
        .chain([source.len()])
        .collect();
    let text = if seed.next(5) == 0 || offsets.len() < 2 {
        "absent".into()
    } else {
        let start = seed.next(offsets.len() - 1);
        let end = start + 1 + seed.next((offsets.len() - start - 1).min(25));
        source[offsets[start]..offsets[end]].to_owned()
    };
    match seed.next(9) {
        0 => SearchAst::MatchAll,
        1 => SearchAst::Literal {
            text,
            field: Some(Field::SymbolName),
            case_mode,
        },
        2 => SearchAst::Regex {
            pattern: [
                "absent|a",
                "a.*a",
                "^$",
                "(?i:client)|Z",
                "client|.*",
                "[Α-Ωα-ω]+",
                "(?i:kelvin)",
            ][seed.next(7)]
            .into(),
            field: None,
            case_mode: CaseMode::Yes,
        },
        3 => SearchAst::Regex {
            pattern: ["^src/", "empty$", ".*rs$"][seed.next(3)].into(),
            field: Some(Field::Path),
            case_mode: CaseMode::Yes,
        },
        4 => SearchAst::Filter(FilterAst::SymbolKind(
            [SymbolKind::Class, SymbolKind::Method][seed.next(2)],
        )),
        5 => SearchAst::Filter(FilterAst::Symbol {
            name: SymbolNameMatcher::Contains { text, case_mode },
            kinds: [
                SymbolKinds::NONE.with(SymbolKind::Class),
                SymbolKinds::NONE.with(SymbolKind::Method),
                SymbolKinds::ALL.without(SymbolKind::Class),
            ][seed.next(3)],
        }),
        _ => SearchAst::Literal {
            text,
            field: None,
            case_mode,
        },
    }
}

#[test]
fn generated_substrings_boolean_ranges_projections_and_pages_match_independent_oracle() {
    let inventory: Vec<_> = [
        (
            "src/a.rs",
            "IChatClient\nclient.call(); client_call αβ café Kelvin\n",
        ),
        ("tests/b.rs", "CLIENT separate\ncall aaaaaa\n"),
        ("src/empty", ""),
        ("src/false.rs", "cli lie ien ent\n"),
        (
            "src/long.rs",
            "identifierlongerthanfortyandsixtyfourbytesABCDEFGHIJKLMNOPQRSTUVWXYZ123456789",
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (path, content))| OracleFile {
        path: path.into(),
        content: content.into(),
        language: "rust".into(),
        symbols: if i == 0 {
            vec![
                ("IChatClient".into(), SymbolKind::Class),
                ("Deprecated".into(), SymbolKind::Method),
            ]
        } else {
            vec![]
        },
    })
    .collect();
    let mut seed = Seed(0x5e_c1a551c);
    let queries: Vec<_> = (0..160)
        .map(|_| {
            let a = leaf(&mut seed, &inventory);
            let b = leaf(&mut seed, &inventory);
            let c = leaf(&mut seed, &inventory);
            match seed.next(5) {
                0 => a,
                1 => SearchAst::And(vec![a, b]),
                2 => SearchAst::Or(vec![a, b]),
                3 => SearchAst::And(vec![a, SearchAst::Not(Box::new(b))]),
                _ => SearchAst::Or(vec![SearchAst::And(vec![a, b]), c]),
            }
        })
        .collect();
    for partitions in [1, 3] {
        let engine = SearchEngine::new();
        let mut fixtures = Vec::new();
        for repository in [1, 2] {
            for partition in 0..partitions {
                let inputs = inventory
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % partitions as usize == partition as usize)
                    .map(|(_, o)| {
                        let mut input = file(&o.path, &o.content);
                        for (name, kind) in &o.symbols {
                            input.symbols.push(symbol(
                                &input,
                                name,
                                match kind {
                                    SymbolKind::Class => corfedo_extract::SymbolType::Class,
                                    _ => corfedo_extract::SymbolType::Method,
                                },
                                0,
                                input.content.len() as u32,
                            ));
                        }
                        input
                    })
                    .collect();
                fixtures.push(fixture(
                    identity(repository, repository as u128),
                    partition,
                    partitions,
                    inputs,
                ));
            }
        }
        install(&engine, &fixtures, 1);
        for (i, query) in queries.iter().enumerate() {
            let expected: BTreeMap<_, _> = inventory
                .iter()
                .filter_map(|o| {
                    let matched = evaluate(query, o);
                    matched.matched.then_some((o.path.clone(), matched.ranges))
                })
                .collect();
            for projection in [
                ResultType::FileMatch,
                ResultType::FileName,
                ResultType::Repository,
            ] {
                let mut req = request(&engine, query.clone());
                req.options.result_type = projection;
                req.options.snippet_bytes = 0;
                req.options.page_size = 2;
                req.options.max_ranges_per_hit = 3;
                if i % 2 == 0 {
                    req.query = PreparedQuery::new(query.clone()).unwrap().into();
                }
                let mut actual = BTreeMap::new();
                let mut repositories = BTreeSet::new();
                loop {
                    let page = engine
                        .search(None, req.clone(), Cancellation::default())
                        .unwrap();
                    assert!(page.execution.complete(), "{query:?} {:?}", page.execution);
                    req.after = page.next.clone();
                    for r in page.results {
                        match r {
                            SearchResult::Repository(rank) => {
                                assert!(repositories.insert(rank.identity))
                            }
                            SearchResult::File(f) => {
                                let ranges = f.content_match.as_ref().map(|c| {
                                    c.ranges
                                        .iter()
                                        .map(|r| (r.start(), r.end()))
                                        .collect::<Vec<_>>()
                                });
                                assert!(
                                    expected.contains_key(f.file.path.as_str()),
                                    "unexpected {} {query:?}",
                                    f.file.path.as_str()
                                );
                                if projection == ResultType::FileName {
                                    assert!(ranges.is_none());
                                } else {
                                    // The ranges the reference renders, before truncation; a hit
                                    // without ranges has no content match.
                                    let position = f.rank.identity.file;
                                    let shard = fixtures
                                        .iter()
                                        .find(|s| {
                                            s.reference.content().repository_id
                                                == position.repository_id
                                                && s.reference.partition().unwrap().ordinal()
                                                    == position.partition
                                        })
                                        .unwrap();
                                    let golden = reference::ranges(
                                        &PreparedQuery::new(query.clone()).unwrap(),
                                        &shard.reader,
                                        position.file_ordinal,
                                        req.options.max_file_bytes,
                                    );
                                    match &ranges {
                                        None => assert!(golden.is_empty(), "{query:?}"),
                                        // Truncation keeps three of them, by tier.
                                        Some(kept) => {
                                            let c = f.content_match.as_ref().unwrap();
                                            assert_eq!(
                                                kept,
                                                &reference::kept_ranges(
                                                    &shard.reader,
                                                    position.file_ordinal,
                                                    &golden,
                                                    3
                                                ),
                                                "{query:?} {} {golden:?}",
                                                f.file.path.as_str()
                                            );
                                            assert_eq!(c.ranges_truncated, golden.len() > 3);
                                        }
                                    }
                                }
                                assert!(
                                    actual
                                        .insert(
                                            (
                                                f.file.build.repository_id,
                                                f.file.path.as_str().to_owned()
                                            ),
                                            ranges
                                        )
                                        .is_none()
                                );
                            }
                        }
                    }
                    if page.next.is_none() {
                        break;
                    }
                }
                assert_eq!(
                    repositories.len(),
                    if projection != ResultType::Repository || expected.is_empty() {
                        0
                    } else {
                        2
                    },
                    "{query:?}"
                );
                assert_eq!(
                    actual.len(),
                    if projection == ResultType::Repository {
                        0
                    } else {
                        2 * expected.len()
                    }
                );
            }
        }
    }
}
