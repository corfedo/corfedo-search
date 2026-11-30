mod common;
use common::*;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
use std::collections::BTreeSet;

fn input(
    engine: &SearchEngine,
    matcher: SymbolNameMatcher,
    kind: Option<SymbolKind>,
) -> SymbolLookupRequest {
    let search = request(engine, SearchAst::MatchAll);
    SymbolLookupRequest {
        scope: search.scope,
        builds: search.builds,
        name: PreparedQuery::new(SearchAst::Filter(FilterAst::SymbolName(matcher))).unwrap(),
        kind,
        path: None,
        language: None,
        page_size: 20,
        max_file_bytes: SearchOptions::default().max_file_bytes,
        budget: search.budget,
        after: None,
    }
}

#[test]
fn name_and_kind_match_the_same_declaration_and_keep_real_hydration_targets() {
    let engine = SearchEngine::new();
    let f = declarations(
        "src/a.rs",
        &[
            ("Client", corfedo_extract::SymbolType::Class),
            ("Other", corfedo_extract::SymbolType::Method),
        ],
    );
    let expected = f.symbols[0].clone();
    install(&engine, &[fixture(identity(1, 1), 0, 1, vec![f])], 1);
    let name = || SymbolNameMatcher::Equals {
        text: "Client".into(),
        case_mode: CaseMode::Yes,
    };
    let absent = engine
        .lookup_symbols(
            input(&engine, name(), Some(SymbolKind::Method)),
            Cancellation::default(),
        )
        .unwrap();
    assert!(absent.execution.complete());
    assert_eq!(absent.totals.declarations, 0);
    let request = input(&engine, name(), Some(SymbolKind::Class));
    let page = engine
        .lookup_symbols(request.clone(), Cancellation::default())
        .unwrap();
    assert!(page.execution.complete());
    assert_eq!(page.totals.declarations, 1);
    assert_eq!(page.hits.len(), 1);
    let target = &page.hits[0].target;
    assert_eq!(target.symbol_ordinal, Some(0));
    assert_eq!(
        target.range,
        ByteRange::new(expected.byte_start.into(), expected.byte_end.into()).unwrap()
    );
    let hydrated = engine
        .hydrate(
            &request.scope,
            &request.builds,
            std::slice::from_ref(target),
            16,
            request.budget,
            Cancellation::default(),
        )
        .unwrap();
    assert_eq!(hydrated.matches[0].symbol.as_ref().unwrap().name, "Client");
}

#[test]
fn lookup_enumerates_declarations_with_case_regex_path_and_page_bounds() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                declarations(
                    "src/a.rs",
                    &[
                        ("Client", corfedo_extract::SymbolType::Class),
                        ("CLIENT", corfedo_extract::SymbolType::Class),
                    ],
                ),
                declarations(
                    "vendor/b.rs",
                    &[("Client", corfedo_extract::SymbolType::Class)],
                ),
            ],
        )],
        1,
    );
    for (mode, count) in [(CaseMode::Yes, 2), (CaseMode::No, 3)] {
        let page = engine
            .lookup_symbols(
                input(
                    &engine,
                    SymbolNameMatcher::Contains {
                        text: "Client".into(),
                        case_mode: mode,
                    },
                    None,
                ),
                Cancellation::default(),
            )
            .unwrap();
        assert_eq!(page.totals.declarations, count);
        assert!(page.execution.complete());
    }
    let mut req = input(
        &engine,
        SymbolNameMatcher::Regex {
            pattern: "(?i:client)$".into(),
            case_mode: CaseMode::Yes,
        },
        None,
    );
    req.path = Some(
        PreparedQuery::new(SearchAst::Regex {
            pattern: "^src/".into(),
            field: Some(Field::Path),
            case_mode: CaseMode::Yes,
        })
        .unwrap(),
    );
    req.page_size = 1;
    let page = engine.lookup_symbols(req, Cancellation::default()).unwrap();
    assert!(page.execution.complete());
    assert!(page.has_more);
    assert_eq!(page.totals.declarations, 2);
    assert_eq!(page.hits.len(), 1);
}

#[test]
fn metadata_lookup_is_bounded_and_cancellation_is_not_exact() {
    let engine = SearchEngine::new();
    let mut f = file("a.rs", &"x".repeat(1_000_000));
    f.symbols.push(symbol(
        &f,
        "Client",
        corfedo_extract::SymbolType::Class,
        0,
        10,
    ));
    install(&engine, &[fixture(identity(1, 1), 0, 1, vec![f])], 1);
    let mut req = input(
        &engine,
        SymbolNameMatcher::Equals {
            text: "Client".into(),
            case_mode: CaseMode::Yes,
        },
        None,
    );
    req.budget.max_work_units = 100_000;
    let page = engine
        .lookup_symbols(req.clone(), Cancellation::default())
        .unwrap();
    assert!(page.execution.complete());
    assert_eq!(page.totals.declarations, 1);
    let cancel = Cancellation::default();
    cancel.cancel();
    let page = engine.lookup_symbols(req.clone(), cancel).unwrap();
    assert!(!page.execution.complete());
    assert!(page.hits.is_empty());
    assert!(
        page.execution
            .partial_reasons
            .contains(&PartialReason::Cancelled)
    );
    req.max_file_bytes = 1;
    let page = engine.lookup_symbols(req, Cancellation::default()).unwrap();
    assert!(!page.execution.complete());
    assert!(page.hits.is_empty());
    assert!(
        page.execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip)
    );
}

fn scan_matches(matcher: &SymbolNameMatcher, name: &str) -> bool {
    match matcher {
        SymbolNameMatcher::Equals { text, case_mode } => {
            if case_mode.literal_sensitive(text) {
                name == text
            } else {
                name.eq_ignore_ascii_case(text)
            }
        }
        SymbolNameMatcher::Contains { text, case_mode } => {
            if case_mode.literal_sensitive(text) {
                name.contains(text)
            } else {
                name.as_bytes()
                    .windows(text.len())
                    .any(|window| window.eq_ignore_ascii_case(text.as_bytes()))
            }
        }
        SymbolNameMatcher::Regex { pattern, case_mode } => regex::RegexBuilder::new(pattern)
            .case_insensitive(!case_mode.regex_sensitive(pattern).unwrap())
            .build()
            .unwrap()
            .is_match(name),
        SymbolNameMatcher::Words { words, phrase } => {
            name_words(name.as_bytes(), words, *phrase, &mut 0)
        }
    }
}

#[test]
fn name_words_match_any_naming_style_and_language_narrows_the_files() {
    use corfedo_extract::SymbolType::*;
    let engine = SearchEngine::new();
    let mut go = declarations("pkg/policy.go", &[("DISCOUNT_POLICY", Const)]);
    go.language = "go".into();
    let rust = declarations(
        "src/a.rs",
        &[
            ("DiscountPolicy", Class),
            ("PolicyDiscount", Function),
            ("Discounts", Function),
        ],
    );
    let fixtures = [fixture(identity(1, 1), 0, 1, vec![go, rust])];
    install(&engine, &fixtures, 1);
    let names = |matcher, language: Option<&str>| {
        let mut request = input(&engine, matcher, None);
        request.language = language.map(str::to_owned);
        let page = engine
            .lookup_symbols(request, Cancellation::default())
            .unwrap();
        assert!(page.execution.complete());
        let reader = &fixtures[0].reader;
        page.hits
            .iter()
            .map(|hit| {
                let first = reader.file(hit.target.file.file_ordinal).symbols().start;
                reader
                    .symbol(first + hit.rank.identity.ordinal)
                    .name()
                    .to_owned()
            })
            .collect::<BTreeSet<_>>()
    };
    let words = |phrase| SymbolNameMatcher::Words {
        words: vec!["discount".into(), "policy".into()],
        phrase,
    };
    let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(
        names(words(false), None),
        set(&["DISCOUNT_POLICY", "DiscountPolicy", "PolicyDiscount"])
    );
    assert_eq!(
        names(words(true), None),
        set(&["DISCOUNT_POLICY", "DiscountPolicy"])
    );
    assert_eq!(names(words(false), Some("GO")), set(&["DISCOUNT_POLICY"]));
}

#[test]
fn indexed_lookup_matches_a_full_symbol_scan_and_preserves_local_ordinals() {
    use corfedo_extract::SymbolType::*;
    let engine = SearchEngine::new();
    let fixtures = [fixture(
        identity(1, 1),
        0,
        1,
        vec![
            file("a-empty.rs", ""),
            declarations(
                "b.rs",
                &[("Client", Class), ("client", Method), ("XY", Function)],
            ),
            file("c-empty.rs", ""),
            declarations(
                "d.rs",
                &[
                    ("OtherClient", Class),
                    ("Client", Function),
                    ("CLIENT", Method),
                    ("X", Function),
                    // Every Client trigram occurs, but Client is not a substring.
                    ("Cli_lie_ien_ent", Class),
                    ("café", Function),
                    ("CAFÉ", Function),
                    ("Οmega", Function),
                    ("οmega", Function),
                ],
            ),
            file("e-empty.rs", ""),
        ],
    )];
    install(&engine, &fixtures, 1);
    let mut matchers = Vec::new();
    for text in [
        "Client", "client", "XY", "X", "caf", "café", "Οmega", "missing",
    ] {
        for case_mode in [CaseMode::Yes, CaseMode::No, CaseMode::Auto] {
            matchers.push(SymbolNameMatcher::Equals {
                text: text.into(),
                case_mode,
            });
            matchers.push(SymbolNameMatcher::Contains {
                text: text.into(),
                case_mode,
            });
        }
    }
    for pattern in [
        "Client$",
        "Client|XY",
        "Client|X",
        ".*",
        "(?i:client)$",
        "[Οο]mega",
    ] {
        for case_mode in [CaseMode::Yes, CaseMode::No, CaseMode::Auto] {
            matchers.push(SymbolNameMatcher::Regex {
                pattern: pattern.into(),
                case_mode,
            });
        }
    }
    for (words, phrase) in [
        ("client", false),
        ("other client", false),
        ("client other", true),
        ("other client", true),
        ("caf", false),
    ] {
        matchers.push(SymbolNameMatcher::Words {
            words: words.split(' ').map(str::to_owned).collect(),
            phrase,
        });
    }
    for matcher in matchers {
        let expected: BTreeSet<_> = (0..fixtures[0].reader.symbol_count())
            .map(|i| fixtures[0].reader.symbol(i))
            .filter(|s| scan_matches(&matcher, s.name()))
            .map(|s| (s.file(), s.local_index()))
            .collect();
        let request = input(&engine, matcher.clone(), None);
        let page = engine
            .lookup_symbols(request.clone(), Cancellation::default())
            .unwrap();
        assert!(page.execution.complete(), "{matcher:?}");
        assert_eq!(
            page.totals.declarations,
            expected.len() as u64,
            "{matcher:?}"
        );
        assert!(!page.has_more);
        let actual: BTreeSet<_> = page
            .hits
            .iter()
            .map(|hit| {
                assert_eq!(hit.rank.identity.file, hit.target.file);
                assert_eq!(Some(hit.rank.identity.ordinal), hit.target.symbol_ordinal);
                let reader = &fixtures[0].reader;
                let declaration = reader.symbol(
                    reader.file(hit.target.file.file_ordinal).symbols().start
                        + hit.rank.identity.ordinal,
                );
                assert_eq!(hit.target.range, declaration.byte_range());
                (hit.target.file.file_ordinal, hit.rank.identity.ordinal)
            })
            .collect();
        assert_eq!(actual, expected, "{matcher:?}");
        if !page.hits.is_empty() {
            let targets: Vec<_> = page.hits.iter().map(|hit| hit.target.clone()).collect();
            let hydrated = engine
                .hydrate(
                    &request.scope,
                    &request.builds,
                    &targets,
                    16,
                    request.budget,
                    Cancellation::default(),
                )
                .unwrap();
            assert!(hydrated.execution.complete());
            for (item, target) in hydrated.matches.iter().zip(targets) {
                let reader = &fixtures[0].reader;
                let declaration = reader.symbol(
                    reader.file(target.file.file_ordinal).symbols().start
                        + target.symbol_ordinal.unwrap(),
                );
                assert_eq!(item.symbol.as_ref().unwrap().name, declaration.name());
            }
        }
    }
}

#[test]
fn rare_symbol_postings_complete_with_a_budget_that_cannot_scan_the_shard() {
    use corfedo_extract::SymbolType::Function;
    let engine = SearchEngine::new();
    let mut files: Vec<_> = (0..128)
        .map(|file| {
            let mut f = declarations(&format!("src/f{file:03}.rs"), &[]);
            f.symbols = (0..128)
                .map(|i| symbol(&f, &format!("CommonDeclaration{i:03}"), Function, 0, 10))
                .collect();
            f
        })
        .collect();
    let f = &mut files[64];
    f.symbols.push(symbol(f, "UniqueNeedle", Function, 0, 10));
    let fixture = fixture(identity(1, 1), 0, 1, files);
    assert_eq!(fixture.reader.symbol_count(), 16_385);
    install(&engine, &[fixture], 1);
    let mut req = input(
        &engine,
        SymbolNameMatcher::Equals {
            text: "UniqueNeedle".into(),
            case_mode: CaseMode::Yes,
        },
        None,
    );
    req.page_size = 1;
    req.budget.max_work_units = 10_000;
    let indexed = engine
        .lookup_symbols(req.clone(), Cancellation::default())
        .unwrap();
    assert!(indexed.execution.complete(), "{:?}", indexed.execution);
    assert_eq!(indexed.totals.declarations, 1);
    assert_eq!(indexed.hits.len(), 1);
    assert_eq!(indexed.hits[0].target.file.file_ordinal, 64);
    assert!(indexed.execution.work_units < 10_000);
    // An equivalent regex deliberately without usable trigrams forces verification
    // of the full symbol universe, establishing the scan's work-budget lower bound.
    req.name = PreparedQuery::new(SearchAst::Filter(FilterAst::SymbolName(
        SymbolNameMatcher::Regex {
            pattern: "^UniqueNeedle$|^.$".into(),
            case_mode: CaseMode::Yes,
        },
    )))
    .unwrap();
    let regex_preparation = plan::QueryPlan::from_prepared(req.name.clone())
        .unwrap()
        .preparation_units();
    req.budget.max_work_units += regex_preparation;
    let scan = engine
        .lookup_symbols(req.clone(), Cancellation::default())
        .unwrap();
    assert!(scan.execution.work_units >= regex_preparation);
    assert!(!scan.execution.complete());
    assert!(
        scan.execution
            .partial_reasons
            .contains(&PartialReason::WorkLimit)
    );
    req.budget = ExecutionBudget::default();
    let complete_scan = engine.lookup_symbols(req, Cancellation::default()).unwrap();
    assert!(complete_scan.execution.complete());
    assert_eq!(complete_scan.hits.len(), indexed.hits.len());
    // Only literal matches carry the case-exact bonus, so the regex ranks no higher.
    for (scanned, indexed) in complete_scan.hits.iter().zip(&indexed.hits) {
        assert_eq!(scanned.rank.identity, indexed.rank.identity);
        assert!(scanned.rank.relevance < indexed.rank.relevance);
        assert_eq!(scanned.target, indexed.target);
    }
    assert_eq!(complete_scan.totals, indexed.totals);
    assert!(
        complete_scan.execution.work_units - regex_preparation > 10 * indexed.execution.work_units
    );
    println!(
        "indexed work: {}; scan work excluding regex preparation: {}",
        indexed.execution.work_units,
        complete_scan.execution.work_units - regex_preparation
    );
}

#[test]
fn lookup_prunes_shards_without_symbol_trigrams_before_file_policy_checks() {
    let engine = SearchEngine::new();
    let mut absent = declarations(
        "absent.rs",
        &[("Other", corfedo_extract::SymbolType::Function)],
    );
    absent.content.resize(100_000, b'x');
    let found = declarations(
        "needle.rs",
        &[("UniqueNeedle", corfedo_extract::SymbolType::Function)],
    );
    install(
        &engine,
        &[
            fixture(identity(1, 1), 0, 2, vec![absent]),
            fixture(identity(1, 1), 1, 2, vec![found]),
        ],
        1,
    );
    let mut req = input(
        &engine,
        SymbolNameMatcher::Equals {
            text: "UniqueNeedle".into(),
            case_mode: CaseMode::Yes,
        },
        None,
    );
    req.max_file_bytes = 1024;
    let page = engine
        .lookup_symbols(req.clone(), Cancellation::default())
        .unwrap();
    assert!(page.execution.complete());
    assert_eq!(page.execution.artifacts_examined, 1);
    assert_eq!(page.totals.declarations, 1);
    assert_eq!(page.hits[0].target.file.partition, 1);
    // With no trigrams, the oversize file is visited and explicitly skipped.
    req.name = PreparedQuery::new(SearchAst::Filter(FilterAst::SymbolName(
        SymbolNameMatcher::Regex {
            pattern: ".*".into(),
            case_mode: CaseMode::Yes,
        },
    )))
    .unwrap();
    let scan = engine.lookup_symbols(req, Cancellation::default()).unwrap();
    assert!(!scan.execution.complete());
    assert!(
        scan.execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip)
    );
}

#[test]
fn pages_continue_past_a_skipped_file() {
    let engine = SearchEngine::new();
    let mut large = declarations(
        "large.rs",
        &[("NeedleLarge", corfedo_extract::SymbolType::Function)],
    );
    large.content.resize(100_000, b'x');
    let small = |path: &str, name: &str| {
        declarations(path, &[(name, corfedo_extract::SymbolType::Function)])
    };
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![large, small("a.rs", "NeedleA"), small("b.rs", "NeedleB")],
        )],
        1,
    );
    let mut request = input(
        &engine,
        SymbolNameMatcher::Regex {
            pattern: "Needle.*".into(),
            case_mode: CaseMode::Yes,
        },
        None,
    );
    request.max_file_bytes = 1024;
    request.page_size = 1;
    let skipped = |page: &corfedo_search::SymbolLookupPage| {
        page.execution.partial_reasons == [PartialReason::FilePolicySkip]
    };
    let first = engine
        .lookup_symbols(request.clone(), Cancellation::default())
        .unwrap();
    assert!(skipped(&first) && first.has_more);
    assert_eq!((first.hits.len(), first.totals.declarations), (1, 2));
    request.after = Some(first.hits[0].rank.clone());
    let second = engine
        .lookup_symbols(request, Cancellation::default())
        .unwrap();
    assert!(skipped(&second) && !second.has_more);
    assert_eq!(second.hits.len(), 1);
    assert_ne!(second.hits[0].target, first.hits[0].target);
}

#[test]
fn superindex_absence_completes_before_allocating_symbol_posting_lists() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![declarations(
                "a.rs",
                &[("Other", corfedo_extract::SymbolType::Function)],
            )],
        )],
        1,
    );
    // This name has enough distinct trigrams that preparing their posting lists
    // exceeds the budget. The superindex can prove absence from a single gram.
    let text = (0..100).map(|i| format!("Needle{i:03}")).collect();
    let mut req = input(
        &engine,
        SymbolNameMatcher::Equals {
            text,
            case_mode: CaseMode::Yes,
        },
        None,
    );
    req.page_size = 1;
    req.budget.max_work_units = 2_000;
    let page = engine.lookup_symbols(req, Cancellation::default()).unwrap();
    assert!(page.execution.complete(), "{:?}", page.execution);
    assert_eq!(page.execution.artifacts_examined, 0);
    assert_eq!(page.totals.declarations, 0);
    assert!(page.hits.is_empty());
}

#[test]
fn impl_blocks_declare_nothing_and_constructors_and_properties_have_their_own_kinds() {
    use corfedo_extract::SymbolType;
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                declarations("src/parser.rs", &[("Parser", SymbolType::Struct)]),
                declarations(
                    "src/display.rs",
                    &[
                        ("Parser", SymbolType::Impl),
                        ("new", SymbolType::Constructor),
                        ("len", SymbolType::Property),
                    ],
                ),
            ],
        )],
        1,
    );
    let equals = |text: &str| SymbolNameMatcher::Equals {
        text: text.into(),
        case_mode: CaseMode::Yes,
    };
    let found = |matcher, kind| {
        engine
            .lookup_symbols(input(&engine, matcher, kind), Cancellation::default())
            .unwrap()
            .totals
            .declarations
    };
    assert_eq!(found(equals("Parser"), None), 1);
    assert_eq!(found(equals("new"), Some(SymbolKind::Constructor)), 1);
    assert_eq!(found(equals("new"), Some(SymbolKind::Method)), 0);
    assert_eq!(found(equals("len"), Some(SymbolKind::Property)), 1);
    assert_eq!(found(equals("len"), Some(SymbolKind::Variable)), 0);
    let filtered = |filter| paths(&run(&engine, SearchAst::Filter(filter)));
    assert_eq!(
        filtered(FilterAst::SymbolName(equals("Parser"))),
        BTreeSet::from(["src/parser.rs".to_owned()])
    );
    let display = BTreeSet::from(["src/display.rs".to_owned()]);
    assert_eq!(
        filtered(FilterAst::SymbolKind(SymbolKind::Constructor)),
        display
    );
    assert_eq!(
        filtered(FilterAst::SymbolKind(SymbolKind::Property)),
        display
    );
    for kind in [SymbolKind::Type, SymbolKind::Method, SymbolKind::Variable] {
        assert!(filtered(FilterAst::SymbolKind(kind)).is_empty());
    }
}

/// Three repositories over five shards, files in three languages and several directories, with
/// declarations whose names contain `item` in several cases and kinds, so that their relevance
/// differs and ties occur.
fn items_corpus() -> (SearchEngine, Vec<Fixture>) {
    use corfedo_extract::SymbolType::*;
    let engine = SearchEngine::new();
    let names = [
        ("Item", Class),
        ("item", Function),
        ("ITEMS", Const),
        ("ListItem", Method),
        ("other", Function),
        ("item_list", Struct),
    ];
    let mut fixtures = vec![];
    for (repository, partitions) in [(1u64, 2u32), (2, 1), (3, 2)] {
        for partition in 0..partitions {
            let files = (0..6)
                .map(|i| {
                    let dir = ["src", "tests", "vendor", "src/a", "src/b", "docs"][i];
                    let stem = ["item", "list", "main"][i % 3];
                    let mut f =
                        declarations(&format!("{dir}/p{partition}/{stem}.rs"), &names[i % 3..]);
                    f.language = ["rust", "go", "c++"][(i + partition as usize) % 3].into();
                    f
                })
                .collect();
            fixtures.push(fixture(
                identity(repository, u128::from(repository)),
                partition,
                partitions,
                files,
            ));
        }
    }
    install(&engine, &fixtures, 1);
    (engine, fixtures)
}

fn items() -> SymbolNameMatcher {
    SymbolNameMatcher::Contains {
        text: "item".into(),
        case_mode: CaseMode::No,
    }
}

#[test]
fn pages_followed_through_after_return_every_hit_once_in_order_key_order() {
    let (engine, _) = items_corpus();
    let mut request = input(&engine, items(), None);
    request.page_size = MAX_PAGE_SIZE;
    let all = engine
        .lookup_symbols(request, Cancellation::default())
        .unwrap();
    assert!(all.execution.complete());
    assert!(!all.has_more);
    assert!(all.hits.len() > 50, "{}", all.hits.len());
    assert_eq!(all.totals.declarations, all.hits.len() as u64);
    let keys: Vec<_> = all.hits.iter().map(|h| order::symbol(&h.rank)).collect();
    assert!(keys.windows(2).all(|w| w[0] < w[1]));
    assert!(
        all.hits
            .windows(2)
            .any(|w| w[0].rank.relevance == w[1].rank.relevance)
    );
    let expected: Vec<_> = all
        .hits
        .iter()
        .map(|h| (h.rank.clone(), h.target.clone()))
        .collect();
    for page_size in [1, 2, 7] {
        let mut request = input(&engine, items(), None);
        request.page_size = page_size;
        let mut walked = vec![];
        loop {
            let page = engine
                .lookup_symbols(request.clone(), Cancellation::default())
                .unwrap();
            assert!(page.execution.complete());
            assert!(page.hits.len() <= page_size);
            assert_eq!(page.totals, all.totals, "{page_size}");
            walked.extend(page.hits.iter().map(|h| (h.rank.clone(), h.target.clone())));
            assert_eq!(page.has_more, walked.len() < expected.len(), "{page_size}");
            if !page.has_more {
                break;
            }
            request.after = Some(page.hits.last().unwrap().rank.clone());
        }
        assert_eq!(walked, expected, "{page_size}");
    }
    // After the last hit a page is empty; its totals stay those of the whole scope.
    let mut request = input(&engine, items(), None);
    request.after = Some(all.hits.last().unwrap().rank.clone());
    let page = engine
        .lookup_symbols(request, Cancellation::default())
        .unwrap();
    assert!(page.hits.is_empty() && !page.has_more);
    assert_eq!(page.totals, all.totals);
}

#[test]
fn totals_count_every_matching_declaration_per_repository_and_language_on_every_page() {
    let (engine, fixtures) = items_corpus();
    let matcher = items();
    let mut repositories = std::collections::BTreeMap::<RepositoryId, u64>::new();
    let mut languages = std::collections::BTreeMap::<String, u64>::new();
    for fixture in &fixtures {
        let reader = &fixture.reader;
        for i in 0..reader.symbol_count() {
            let symbol = reader.symbol(i);
            if scan_matches(&matcher, symbol.name()) {
                *repositories
                    .entry(fixture.reference.content().repository_id)
                    .or_default() += 1;
                *languages
                    .entry(reader.file(symbol.file()).language().to_owned())
                    .or_default() += 1;
            }
        }
    }
    let declarations: u64 = repositories.values().sum();
    assert_eq!(languages.values().sum::<u64>(), declarations);
    assert_eq!((repositories.len(), languages.len()), (3, 3));
    let mut request = input(&engine, matcher, None);
    request.page_size = 1;
    let first = engine
        .lookup_symbols(request.clone(), Cancellation::default())
        .unwrap();
    assert!(first.execution.complete() && first.has_more);
    assert_eq!(first.totals.declarations, declarations);
    assert_eq!(first.totals.repositories, repositories);
    assert_eq!(first.totals.languages, languages);
    request.after = Some(first.hits[0].rank.clone());
    let second = engine
        .lookup_symbols(request.clone(), Cancellation::default())
        .unwrap();
    assert!(second.execution.complete());
    assert!(second.hits[0].rank > first.hits[0].rank);
    assert_eq!(second.totals, first.totals);
    // A language narrows the totals to its files.
    request.language = Some("GO".into());
    let go = engine
        .lookup_symbols(request, Cancellation::default())
        .unwrap();
    assert_eq!(go.totals.declarations, languages["go"]);
    assert_eq!(
        go.totals.languages,
        std::collections::BTreeMap::from([("go".to_owned(), languages["go"])])
    );
    assert_eq!(
        go.totals.repositories.values().sum::<u64>(),
        languages["go"]
    );
}

#[test]
fn an_after_that_is_not_a_declaration_order_key_does_not_parse() {
    let file = FilePosition {
        repository_id: RepositoryId::new(7).unwrap(),
        partition: 2,
        file_ordinal: u32::MAX,
    };
    let rank = SymbolRank {
        relevance: 1_234,
        identity: SymbolIdentity { file, ordinal: 9 },
    };
    let key = order::symbol(&rank);
    assert_eq!(key.len(), 29);
    assert_eq!(order::parse_symbol(&key), Some(rank));
    let mut trailing = key.clone();
    trailing.push(0);
    let mut no_repository = key.clone();
    no_repository[9..17].fill(0);
    let mut other_projection = key.clone();
    other_projection[0] = order::USAGE;
    // A file-match key has the same length as a declaration key.
    let file_match = order::ranked(order::FILE_MATCH, &RankKey::new(1, 0, HitIdentity { file }));
    assert_eq!(file_match.len(), key.len());
    for (name, key) in [
        ("file match", file_match),
        ("usage", order::usage(&file)),
        ("tally", order::tally(&file)),
        (
            "repository",
            order::repository(&RepositoryRank {
                relevance: 0,
                identity: file.repository_id,
            }),
        ),
        ("other projection", other_projection),
        ("trailing byte", trailing),
        ("truncated", key[..key.len() - 1].to_vec()),
        ("repository 0", no_repository),
        ("empty", vec![]),
    ] {
        assert_eq!(order::parse_symbol(&key), None, "{name}");
    }
}

#[test]
fn a_stopped_lookup_has_no_more_hits_and_lower_bound_totals() {
    let (engine, _) = items_corpus();
    let mut request = input(&engine, items(), None);
    request.page_size = 1;
    let complete = engine
        .lookup_symbols(request.clone(), Cancellation::default())
        .unwrap();
    assert!(complete.execution.complete() && complete.has_more);
    let needed = complete.execution.work_units;
    let mut kept = 0;
    for units in (needed / 2..needed).step_by((needed / 200).max(1) as usize) {
        let mut limited = request.clone();
        limited.budget.max_work_units = units;
        let page = engine
            .lookup_symbols(limited, Cancellation::default())
            .unwrap();
        assert!(
            page.execution
                .partial_reasons
                .contains(&PartialReason::WorkLimit),
            "{units}"
        );
        assert!(!page.has_more, "{units}");
        assert!(page.totals.declarations <= complete.totals.declarations);
        for (repository, n) in &page.totals.repositories {
            assert!(*n <= complete.totals.repositories[repository]);
        }
        for (language, n) in &page.totals.languages {
            assert!(*n <= complete.totals.languages[language]);
        }
        if page.totals.declarations < complete.totals.declarations {
            kept += page.hits.len();
        }
    }
    // Pages whose scan stopped keep the hit they retained.
    assert!(kept > 0);
    let cancellation = Cancellation::default();
    cancellation.cancel();
    let cancelled = engine
        .lookup_symbols(request.clone(), cancellation)
        .unwrap();
    assert!(
        cancelled
            .execution
            .partial_reasons
            .contains(&PartialReason::Cancelled)
    );
    assert!(cancelled.hits.is_empty() && !cancelled.has_more);
    assert_eq!(cancelled.totals, DeclarationTotals::default());
    let expired = engine
        .lookup_symbols_until(request, Cancellation::default(), std::time::Instant::now())
        .unwrap();
    assert!(
        expired
            .execution
            .partial_reasons
            .contains(&PartialReason::Deadline)
    );
    assert!(!expired.has_more);
}

#[test]
fn a_lookup_whose_deadline_passes_during_the_scan_keeps_the_hits_it_retained() {
    use std::time::{Duration, Instant};
    let (engine, _) = items_corpus();
    let mut request = input(&engine, items(), None);
    request.page_size = MAX_PAGE_SIZE;
    let complete = engine
        .lookup_symbols(request.clone(), Cancellation::default())
        .unwrap();
    assert!(complete.execution.complete());
    let deadline = Instant::now() + Duration::from_millis(300);
    // Once the calling thread has prepared its first shard, the fan-out asks for a worker: the
    // permit source grants none once the deadline has passed, so the calling thread meets the
    // deadline inside that shard, after it has retained hits.
    let workers = fan_out_pool(
        2,
        Box::new(move || {
            while Instant::now() < deadline {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
            None
        }),
    );
    let page = engine
        .lookup_symbols_with_workers(request, Cancellation::default(), deadline, Some(&workers))
        .unwrap();
    assert_eq!(page.execution.partial_reasons, [PartialReason::Deadline]);
    assert!(!page.has_more);
    assert!(page.totals.declarations < complete.totals.declarations);
    assert!(!page.hits.is_empty());
    assert_eq!(page.hits.len(), page.execution.retained_results);
    for hit in &page.hits {
        assert!(
            complete
                .hits
                .iter()
                .any(|h| h.rank == hit.rank && h.target == hit.target)
        );
    }
}

/// One repository over fourteen shards of 1,024 files, each file in a language of its own with
/// a 128-byte label and one declaration: the entries of twelve shards and part of the
/// thirteenth fit the response beside a page of one hit.
fn languages_corpus() -> SearchEngine {
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = (0..14u32)
        .map(|partition| {
            let files = (0..1024u32)
                .map(|i| {
                    let mut f = declarations(
                        &format!("p{partition:02}/f{i:04}.rs"),
                        &[("Item", corfedo_extract::SymbolType::Class)],
                    );
                    f.language = format!("{:0>128}", partition * 1024 + i);
                    f
                })
                .collect();
            fixture(identity(1, 1), partition, 14, files)
        })
        .collect();
    install(&engine, &fixtures, 1);
    engine
}

#[test]
fn totals_whose_entries_would_exceed_the_response_stop_the_lookup() {
    let engine = languages_corpus();
    let mut request = input(
        &engine,
        SymbolNameMatcher::Equals {
            text: "Item".into(),
            case_mode: CaseMode::Yes,
        },
        None,
    );
    request.page_size = 1;
    let room = MAX_RESPONSE_BYTES - 2 * HIT_OVERHEAD_BYTES;
    let bytes = |totals: &DeclarationTotals| {
        TALLY_ENTRY_BYTES * (totals.repositories.len() + totals.languages.len())
            + totals.languages.keys().map(String::len).sum::<usize>()
    };
    let workers = fan_out_pool(4, Box::new(|| Some(Box::new(()) as Box<dyn Send>)));
    for workers in [None, Some(&workers)] {
        let page = engine
            .lookup_symbols_with_workers(
                request.clone(),
                Cancellation::default(),
                std::time::Instant::now() + std::time::Duration::from_secs(60),
                workers,
            )
            .unwrap();
        assert_eq!(
            page.execution.partial_reasons,
            [PartialReason::OutputTruncated]
        );
        assert!(!page.has_more);
        assert_eq!(page.hits.len(), 1);
        assert!(bytes(&page.totals) <= room);
        assert_eq!(
            page.totals.repositories.values().sum::<u64>(),
            page.totals.declarations
        );
        assert_eq!(
            page.totals.languages.values().sum::<u64>(),
            page.totals.declarations
        );
        if workers.is_none() {
            // One thread stops before the first declaration whose entry does not fit.
            let fit = (room - TALLY_ENTRY_BYTES) / (TALLY_ENTRY_BYTES + 128);
            assert_eq!(page.totals.declarations, fit as u64);
        }
    }
}
