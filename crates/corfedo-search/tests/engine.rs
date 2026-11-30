mod common;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
use std::collections::BTreeSet;
#[test]
fn literal_case_whitespace_and_unicode_semantics() {
    let e = small();
    for (text, mode, want) in [
        ("httpclient", CaseMode::Auto, 2),
        ("HttpClient", CaseMode::Auto, 0),
        ("HttpClient", CaseMode::No, 2),
        ("cafe", CaseMode::No, 0),
        ("café", CaseMode::No, 1),
        ("snake", CaseMode::Auto, 1),
        ("alpha BETA", CaseMode::No, 1),
        ("Alpha beta", CaseMode::Yes, 1),
        ("alpha beta", CaseMode::Yes, 0),
    ] {
        let page = run(
            &e,
            SearchAst::Literal {
                text: text.into(),
                field: None,
                case_mode: mode,
            },
        );
        assert_eq!(page.matched(), want, "{text} {mode:?}");
        for h in files(&page) {
            let read = e
                .read_file(
                    &scope(&[1, 2]),
                    &h.file,
                    Some(content::ReadRange::Bytes(target(h).range)),
                    1000,
                )
                .unwrap();
            assert!(read.content.eq_ignore_ascii_case(text.as_bytes()));
        }
    }
}

#[test]
fn boolean_composition_is_order_invariant_and_keeps_positive_spans() {
    let e = small();
    let positives = [
        literal_query("alpha"),
        literal_query("beta"),
        SearchAst::Filter(FilterAst::PathContains("src/".into())),
    ];
    let baseline = run(&e, SearchAst::And(positives.to_vec()));
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let p = run(
            &e,
            SearchAst::And(order.into_iter().map(|i| positives[i].clone()).collect()),
        );
        assert_eq!(files(&p), files(&baseline));
    }
    let p = run(
        &e,
        SearchAst::And(vec![
            literal_query("alpha"),
            SearchAst::Not(Box::new(SearchAst::Filter(FilterAst::PathContains(
                "tests/".into(),
            )))),
        ]),
    );
    assert_eq!(p.matched(), 2);
    assert!(
        files(&p)
            .iter()
            .all(|h| !h.content_match.as_ref().unwrap().ranges.is_empty())
    );
    assert_eq!(
        run(
            &e,
            SearchAst::And(vec![literal_query("alpha"), literal_query("nothing")])
        )
        .matched(),
        0
    );
}

#[test]
fn symbol_kind_name_and_negation_are_file_predicates() {
    let e = small();
    let name = |text: &str| {
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Equals {
            text: text.into(),
            case_mode: CaseMode::No,
        }))
    };
    let kind = |k| SearchAst::Filter(FilterAst::SymbolKind(k));
    for query in [
        SearchAst::And(vec![kind(SymbolKind::Method), name("Alpha")]),
        SearchAst::And(vec![kind(SymbolKind::Function), name("Alpha")]),
        SearchAst::And(vec![name("alpha"), name("beta")]),
        SearchAst::Or(vec![name("alpha"), name("beta")]),
    ] {
        let p = run(&e, query);
        assert_eq!(p.matched(), 1);
        assert!(
            !files(&p)[0]
                .content_match
                .as_ref()
                .unwrap()
                .ranges
                .is_empty()
        );
    }
    let p = run(
        &e,
        SearchAst::And(vec![
            kind(SymbolKind::Method),
            SearchAst::Not(Box::new(name("alpha"))),
        ]),
    );
    assert_eq!(p.matched(), 0);
}

#[test]
fn symbol_filter_matches_name_and_kind_on_one_symbol() {
    let e = small();
    let symbol = |text: &str, kinds: SymbolKinds| {
        SearchAst::Filter(FilterAst::Symbol {
            name: SymbolNameMatcher::Equals {
                text: text.into(),
                case_mode: CaseMode::No,
            },
            kinds,
        })
    };
    let only = |k| SymbolKinds::NONE.with(k);
    for (query, want) in [
        (symbol("Alpha", only(SymbolKind::Function)), 1),
        (symbol("Alpha", only(SymbolKind::Method)), 0),
        (
            symbol("Alpha", SymbolKinds::ALL.without(SymbolKind::Function)),
            0,
        ),
        (
            symbol("Beta", SymbolKinds::ALL.without(SymbolKind::Function)),
            1,
        ),
        (
            symbol("Alpha", only(SymbolKind::Method).with(SymbolKind::Function)),
            1,
        ),
        (symbol("Alpha", SymbolKinds::NONE), 0),
        (
            SearchAst::Or(vec![
                symbol("Alpha", only(SymbolKind::Class)),
                symbol("Gamma", only(SymbolKind::Class)),
            ]),
            1,
        ),
    ] {
        let p = run(&e, query.clone());
        assert_eq!(p.matched(), want, "{query:?}");
        assert!(
            files(&p)
                .iter()
                .all(|h| !h.content_match.as_ref().unwrap().ranges.is_empty())
        );
    }
}

#[test]
fn regex_alternatives_preserve_short_and_literal_free_branches() {
    let e = small();
    for pattern in [
        "unfindable|a",
        "xyz|.*",
        "(?i:alpha)|HTTP",
        "β|Καλη",
        "^|nothing",
        "Alpha|nothing",
    ] {
        let p = run(
            &e,
            SearchAst::Regex {
                pattern: pattern.into(),
                field: None,
                case_mode: corfedo_query::CaseMode::Yes,
            },
        );
        assert!(p.next.is_none());
        assert!(p.matched() > 0, "{pattern}");
    }
    let p = run(
        &e,
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Regex {
            pattern: "unfindable|A".into(),
            case_mode: corfedo_query::CaseMode::Yes,
        })),
    );
    assert_eq!(p.matched(), 1);
}

#[test]
fn scope_filters_and_unknown_tenants() {
    let e = small();
    let mut q = request(&e, literal_query("alpha"));
    q.scope = scope(&[1]);
    q.builds.retain(|b| b.repository_id == repo(1));
    let p = e.search(None, q.clone(), Cancellation::default()).unwrap();
    assert_eq!(p.matched(), 2);
    q.scope = scope(&[]);
    assert!(matches!(
        e.search(None, q.clone(), Cancellation::default()),
        Err(SearchError::OutOfScope)
    ));
    q.scope = ReadScope::new(other_tenant(), [repo(1)]);
    assert!(matches!(
        e.search(None, q, Cancellation::default()),
        Err(SearchError::MissingBuilds)
    ));
    let langs = SearchAst::Or(vec![
        SearchAst::Filter(FilterAst::Language("rust".into())),
        SearchAst::Filter(FilterAst::Language("go".into())),
    ]);
    assert_eq!(run(&e, langs).matched(), 4);
}

#[test]
fn field_filters_globs_paths_and_case() {
    let e = small();
    for filter in [
        FilterAst::PathGlob("src/*.rs".into()),
        FilterAst::PathRegex("^src/".into()),
        FilterAst::PathContains("src/".into()),
    ] {
        assert_eq!(run(&e, SearchAst::Filter(filter)).matched(), 2);
    }
    for (field, text, want) in [
        (Field::Path, "httpclient", 1),
        (Field::Filename, "HttpClient.rs", 1),
        (Field::Extension, "rs", 3),
        (Field::Language, "rust", 4),
    ] {
        assert_eq!(
            run(
                &e,
                SearchAst::Literal {
                    text: text.into(),
                    field: Some(field),
                    case_mode: corfedo_query::CaseMode::No
                }
            )
            .matched(),
            want
        );
    }
}

#[test]
fn malformed_requests_are_checked_before_empty_results() {
    let e = SearchEngine::new();
    let mut q = request(&e, SearchAst::MatchAll);
    q.options.page_size = 0;
    assert!(e.search(None, q, Cancellation::default()).is_err());
    let q = request(
        &e,
        SearchAst::Regex {
            pattern: "(".into(),
            field: None,
            case_mode: corfedo_query::CaseMode::Yes,
        },
    );
    assert!(e.search(None, q, Cancellation::default()).is_err());
    let q = request(&e, SearchAst::Not(Box::new(literal_query("a"))));
    assert!(e.search(None, q, Cancellation::default()).is_err());
}

#[test]
fn a_page_continues_only_while_results_remain() {
    let e = small();
    let mut q = request(&e, SearchAst::MatchAll);
    q.options.page_size = 1;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert_eq!(files(&p).len(), 1);
    assert_eq!(p.next, Some(SearchPosition::FileMatch(rank(files(&p)[0]))));
    let mut q = request(
        &e,
        SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Function)),
    );
    q.options.page_size = 1;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert_eq!(p.matched(), 1);
}

#[test]
fn exact_symbol_name_and_contains_return_one_file_identity() {
    let e = SearchEngine::new();
    let f = declarations(
        "src/a.rs",
        &[
            ("Alpha", SymbolType::Function),
            ("AlphaLong", SymbolType::Function),
            ("Beta", SymbolType::Method),
        ],
    );
    install(&e, &[fixture(identity(1, 1), 0, 1, vec![f])], 1);
    for matcher in [
        SymbolNameMatcher::Equals {
            text: "alpha".into(),
            case_mode: CaseMode::No,
        },
        SymbolNameMatcher::Contains {
            text: "Alpha".into(),
            case_mode: CaseMode::Yes,
        },
    ] {
        let p = run(&e, SearchAst::Filter(FilterAst::SymbolName(matcher)));
        assert_eq!(p.matched(), 1);
        assert_eq!(files(&p)[0].file.path.as_str(), "src/a.rs");
        // Both declarations' stored name ranges are the content's first character.
        assert_eq!(
            files(&p)[0].content_match.as_ref().unwrap().ranges,
            [ByteRange::new(0, 1).unwrap()]
        );
        let keys: BTreeSet<_> = files(&p).into_iter().map(rank).collect();
        assert_eq!(keys.len(), 1);
    }
}

#[test]
fn regex_unicode_case_evidence_preserves_kelvin_and_long_s_matches() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/a.rs", "Kelvin ſtart"),
                file("src/b.rs", "kelvin start"),
                file("src/c.rs", "other"),
            ],
        )],
        1,
    );
    for pattern in ["kelvin", "start", "missing|kelvin", "kelvin|a", "kelvin|.*"] {
        let p = run(
            &e,
            SearchAst::Regex {
                pattern: pattern.into(),
                field: None,
                case_mode: corfedo_query::CaseMode::No,
            },
        );
        assert!(p.next.is_none());
        assert!(
            files(&p).iter().any(|h| h.file.path.as_str() == "src/a.rs"),
            "{pattern}"
        );
    }
}

#[test]
fn symbol_kinds_supply_no_ranges() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![declarations(
                "src/a.rs",
                &[
                    ("Alpha", corfedo_extract::SymbolType::Function),
                    ("Beta", corfedo_extract::SymbolType::Function),
                ],
            )],
        )],
        1,
    );
    let q = SearchAst::Or(vec![
        SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Function)),
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Equals {
            text: "pha".into(),
            case_mode: corfedo_query::CaseMode::Yes,
        })),
    ]);
    let p = run(&e, q);
    assert_eq!(p.matched(), 1);
    assert!(files(&p)[0].content_match.is_none());
}

#[test]
fn small_pages_equal_prefixes_of_the_full_ranking() {
    let e = SearchEngine::new();
    let mut inputs = vec![
        file("aaa/plain.rs", "needle here"),
        file("aab/plain.rs", "a needle and another needle"),
        file("zzzz/needle.rs", "needle"),
    ];
    for i in 0..20 {
        inputs.push(file(
            &format!("zzz/vendor/v{i:02}.rs"),
            &"needle ".repeat(i + 1),
        ));
        inputs.push(file(&format!("mmm/n{i:02}.rs"), "xneedlex"));
    }
    let shard = fixture(identity(1, 1), 0, 1, inputs);
    install(&e, std::slice::from_ref(&shard), 1);
    let ranked = |page_size: usize| {
        let mut q = request(&e, literal_query("needle"));
        q.options.page_size = page_size;
        let page = e.search(None, q, Cancellation::default()).unwrap();
        assert!(page.execution.complete());
        assert_eq!(page.next.is_none(), page_size >= 43);
        files(&page)
            .into_iter()
            .map(|h| {
                (
                    h.file.path.as_str().to_owned(),
                    rank(h),
                    h.content_match.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let full = ranked(100);
    assert_eq!(full.len(), 43);
    assert_eq!(
        full.iter()
            .map(|(path, _, _)| path.clone())
            .collect::<Vec<_>>(),
        reference_paths(&[&shard], literal_query("needle"), ResultType::FileMatch)
    );
    for page_size in 1..=5 {
        assert_eq!(ranked(page_size), full[..page_size]);
    }
}

#[test]
fn a_build_whose_partition_zero_holds_no_files_is_searched_through_its_other_partitions() {
    let e = SearchEngine::new();
    let fixtures = [
        fixture(identity(1, 1), 0, 2, vec![]),
        fixture(
            identity(1, 1),
            1,
            2,
            vec![
                file("dense.txt", "alpha only here\n"),
                file("src/lib.rs", "alpha beta\n"),
            ],
        ),
    ];
    install(&e, &fixtures, 1);
    assert_eq!(builds(&e).len(), 1);
    let page = run(&e, literal_query("alpha"));
    assert_eq!(
        paths(&page),
        BTreeSet::from(["dense.txt".to_owned(), "src/lib.rs".to_owned()])
    );
    assert_eq!(paths(&run(&e, SearchAst::MatchAll)).len(), 2);
    let hit = files(&page)[0];
    let read = e
        .read_file(
            &scope(&[1]),
            &hit.file,
            Some(content::ReadRange::Bytes(target(hit).range)),
            1000,
        )
        .unwrap();
    assert_eq!(read.content, b"alpha");
}
