mod common;
use common::*;
use corfedo_query::*;
use corfedo_search::*;

fn canonical() -> SearchEngine {
    #[derive(serde::Deserialize)]
    struct Source {
        repository: u64,
        path: String,
        content: String,
    }
    let inventory: Vec<Source> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/classic-substring/corpus.json"
    ))
    .unwrap();
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = (1..=4)
        .map(|repository| {
            fixture(
                identity(repository, repository as u128),
                0,
                1,
                inventory
                    .iter()
                    .filter(|f| f.repository == repository)
                    .map(|f| file(&f.path, &f.content))
                    .collect(),
            )
        })
        .collect();
    install(&engine, &fixtures, 1);
    engine
}

fn paths(engine: &SearchEngine, query: SearchAst) -> Vec<String> {
    let page = run(engine, query);
    assert!(page.next.is_none());
    let mut paths: Vec<_> = files(&page)
        .into_iter()
        .map(|h| h.file.path.as_str().to_owned())
        .collect();
    paths.sort();
    paths
}

#[test]
fn interiors_punctuation_and_exact_whitespace() {
    let engine = canonical();
    for needle in ["ichatclient", "chat", "lient.call()", "client.call()"] {
        assert_eq!(
            paths(&engine, literal_query(needle)),
            ["src/IChatClient.cs"],
            "{needle}"
        );
    }
    assert_eq!(
        paths(&engine, literal_query("client call")),
        ["src/space.txt"]
    );
    assert_eq!(
        paths(&engine, literal_query("client")),
        [
            "src/IChatClient.cs",
            "src/client.cs",
            "src/separate.cs",
            "src/space.txt",
            "tests/Case.cs"
        ]
    );
    assert_eq!(
        paths(
            &engine,
            SearchAst::And(vec![literal_query("client"), literal_query("call")])
        ),
        ["src/IChatClient.cs", "src/separate.cs", "src/space.txt"]
    );
}

#[test]
fn canonical_content_ranges_use_original_byte_offsets() {
    let engine = canonical();
    for (text, expected) in [
        ("client", vec![(5, 11), (12, 18)]),
        ("client.call()", vec![(12, 25)]),
    ] {
        let page = run(&engine, literal_query(text));
        assert!(page.execution.complete());
        let hit = files(&page)
            .into_iter()
            .find(|hit| hit.file.path.as_str() == "src/IChatClient.cs")
            .unwrap();
        let content = hit.content_match.as_ref().unwrap();
        assert!(!content.ranges_truncated);
        assert_eq!(
            content
                .ranges
                .iter()
                .map(|range| (range.start(), range.end()))
                .collect::<Vec<_>>(),
            expected,
            "{text}"
        );
    }
}

#[test]
fn overlapping_leaves_merge_before_the_range_cap_independent_of_order() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(identity(1, 1), 0, 1, vec![file("a", "abcdef x")])],
        1,
    );
    let mut expected_rank = None;
    for operands in [["bc", "abcdef", "x"], ["x", "abcdef", "bc"]] {
        let mut req = request(
            &engine,
            SearchAst::And(operands.into_iter().map(literal_query).collect()),
        );
        req.options.max_ranges_per_hit = 1;
        let page = engine.search(None, req, Cancellation::default()).unwrap();
        assert!(page.execution.complete());
        assert!(page.next.is_none());
        assert_eq!(page.matched(), 1);
        let hit = files(&page)[0];
        let content = hit.content_match.as_ref().unwrap();
        assert_eq!(
            content.ranges,
            vec![corfedo_model::ByteRange::new(0, 6).unwrap()]
        );
        assert!(content.ranges_truncated);
        if let Some(expected) = &expected_rank {
            assert_eq!(&rank(hit), expected);
        } else {
            expected_rank = Some(rank(hit));
        }
    }
}

#[test]
fn symbol_predicates_are_existential_on_files() {
    let engine = SearchEngine::new();
    let f = declarations(
        "symbols.rs",
        &[
            ("Client", corfedo_extract::SymbolType::Class),
            ("Deprecated", corfedo_extract::SymbolType::Method),
        ],
    );
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![f, file("plain.rs", "call")],
        )],
        1,
    );
    let name = |s: &str| SearchAst::Literal {
        text: s.into(),
        field: Some(Field::SymbolName),
        case_mode: corfedo_query::CaseMode::No,
    };
    assert_eq!(run(&engine, name("e")).matched(), 1);
    assert!(
        paths(
            &engine,
            SearchAst::And(vec![
                literal_query("alpha"),
                SearchAst::Not(Box::new(name("deprecated")))
            ])
        )
        .is_empty()
    );
    assert_eq!(
        paths(
            &engine,
            SearchAst::Or(vec![name("client"), literal_query("call")])
        ),
        ["plain.rs", "symbols.rs"]
    );
}

fn literal(text: &str, case_mode: CaseMode) -> SearchAst {
    SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode,
    }
}

fn regex_query(pattern: &str, field: Option<Field>, case_mode: CaseMode) -> SearchAst {
    SearchAst::Regex {
        pattern: pattern.into(),
        field,
        case_mode,
    }
}

#[test]
fn smart_case_is_per_leaf_and_ascii_only() {
    let engine = canonical();
    assert_eq!(
        paths(&engine, literal("Client", CaseMode::Auto)),
        ["src/IChatClient.cs"]
    );
    assert_eq!(paths(&engine, literal("Client", CaseMode::No)).len(), 5);
    assert_eq!(paths(&engine, literal("client", CaseMode::Yes)).len(), 4);
    assert_eq!(
        paths(
            &engine,
            SearchAst::And(vec![
                literal("Client", CaseMode::Auto),
                literal("call", CaseMode::Auto)
            ])
        ),
        ["src/IChatClient.cs"]
    );
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("a", "CAFé CAFÉ café żółć🙂Client")],
        )],
        1,
    );
    let hit = run(&engine, literal("café", CaseMode::No));
    assert_eq!(
        files(&hit)[0]
            .content_match
            .as_ref()
            .unwrap()
            .ranges
            .iter()
            .map(|r| (r.start(), r.end()))
            .collect::<Vec<_>>(),
        [(0, 5), (12, 17)]
    );
    let hit = run(&engine, literal("Client", CaseMode::Auto));
    assert_eq!(
        files(&hit)[0].content_match.as_ref().unwrap().ranges[0].end()
            - files(&hit)[0].content_match.as_ref().unwrap().ranges[0].start(),
        6
    );
    for (pattern, expected) in [
        (r"\D+", false),
        (r"\p{Lu}", false),
        (r"(?P<Upper>client)", false),
        (r"[A-Z]", true),
        ("Client", true),
    ] {
        assert_eq!(
            CaseMode::Auto.regex_sensitive(pattern).unwrap(),
            expected,
            "{pattern}"
        );
    }
}

#[test]
fn projections_preserve_predicates_and_repository_same_file_semantics() {
    let engine = canonical();
    for (query, count) in [
        (literal_query("client"), 5),
        (
            SearchAst::And(vec![literal_query("client"), literal_query("call")]),
            3,
        ),
    ] {
        let mut req = request(&engine, query);
        req.options.result_type = ResultType::FileName;
        let page = engine.search(None, req, Cancellation::default()).unwrap();
        assert_eq!(page.matched(), count);
        assert!(files(&page).iter().all(|f| f.content_match.is_none()));
    }
    for (query, ids) in [
        (literal_query("client"), vec![1, 2]),
        (
            SearchAst::And(vec![literal_query("client"), literal_query("call")]),
            vec![1],
        ),
        (SearchAst::MatchAll, vec![1, 2, 3]),
    ] {
        let mut req = request(&engine, query);
        req.options.result_type = ResultType::Repository;
        let page = engine.search(None, req, Cancellation::default()).unwrap();
        assert_eq!(page.matched(), ids.len() as u64);
        assert_eq!(
            page.results
                .iter()
                .map(|r| match r {
                    SearchResult::Repository(r) => r.identity.get(),
                    _ => panic!("wrong projection"),
                })
                .collect::<Vec<_>>(),
            ids
        );
    }
}

#[test]
fn metadata_only_queries_skip_source_policy_and_content_output() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/client_empty.cs", ""),
                file("src/client_large.cs", &"x".repeat(1_000_000)),
            ],
        )],
        1,
    );
    for projection in [
        ResultType::FileMatch,
        ResultType::FileName,
        ResultType::Repository,
    ] {
        let mut req = request(
            &engine,
            regex_query("client", Some(Field::Path), CaseMode::No),
        );
        req.options.result_type = projection;
        req.options.max_file_bytes = 1;
        req.budget.max_work_units = 300_000;
        let page = engine.search(None, req, Cancellation::default()).unwrap();
        assert!(page.execution.complete(), "{:?}", page.execution);
        assert_eq!(
            page.matched(),
            if projection == ResultType::Repository {
                1
            } else {
                2
            }
        );
        assert!(files(&page).iter().all(|f| f.content_match.is_none()));
    }
}

#[test]
fn ranges_merge_true_positive_branches_and_ranking_terms_and_preserve_adjacency() {
    let engine = SearchEngine::new();
    let shard = fixture(identity(1, 1), 0, 1, vec![file("a", "client call aaaaaa")]);
    install(&engine, std::slice::from_ref(&shard), 1);
    for (query, expected) in [
        (literal_query("aaa"), vec![(12, 15), (15, 18)]),
        (
            SearchAst::And(vec![literal_query("client"), literal_query("lient")]),
            vec![(0, 6)],
        ),
        (
            SearchAst::Or(vec![
                SearchAst::And(vec![literal_query("client"), literal_query("missing")]),
                literal_query("call"),
            ]),
            // `client` is a ranking term: its occurrences count outside the false branch.
            vec![(0, 6), (7, 11)],
        ),
        (
            SearchAst::Or(vec![
                SearchAst::And(vec![
                    literal_query("client"),
                    SearchAst::Not(Box::new(literal_query("call"))),
                ]),
                literal_query("aaa"),
            ]),
            vec![(0, 6), (12, 15), (15, 18)],
        ),
        (
            SearchAst::And(vec![
                literal_query("client"),
                SearchAst::Not(Box::new(literal_query("absent"))),
            ]),
            vec![(0, 6)],
        ),
    ] {
        let page = run(&engine, query.clone());
        let ranges = &files(&page)[0].content_match.as_ref().unwrap().ranges;
        let found: Vec<_> = ranges.iter().map(|r| (r.start(), r.end())).collect();
        let prepared = PreparedQuery::new(query).unwrap();
        let max = SearchOptions::default().max_file_bytes;
        assert_eq!(found, reference::ranges(&prepared, &shard.reader, 0, max));
        assert_eq!(found, expected);
    }
}

#[test]
fn captures_are_bounded_without_affecting_truth_or_rank() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("a", &"client ".repeat(300)),
                file("b", "client missing"),
            ],
        )],
        1,
    );
    let mut ranks = None;
    for cap in [1, 32, 256] {
        let mut req = request(&engine, literal_query("client"));
        req.options.max_ranges_per_hit = cap;
        req.options.snippet_bytes = 0;
        let page = engine.search(None, req, Cancellation::default()).unwrap();
        assert!(page.execution.complete());
        assert_eq!(page.matched(), 2);
        let page_ranks: Vec<_> = files(&page).into_iter().map(rank).collect();
        if let Some(expected) = &ranks {
            assert_eq!(&page_ranks, expected);
        } else {
            ranks = Some(page_ranks);
        }
        let content = files(&page)
            .into_iter()
            .find(|h| h.file.path.as_str() == "a")
            .unwrap()
            .content_match
            .as_ref()
            .unwrap();
        assert_eq!(content.ranges.len(), cap);
        assert!(content.ranges_truncated);
        assert!(content.chunks.is_empty());
    }
    let mut req = request(
        &engine,
        SearchAst::And(vec![literal_query("client"), literal_query("missing")]),
    );
    req.options.max_ranges_per_hit = 1;
    let page = engine.search(None, req, Cancellation::default()).unwrap();
    assert_eq!(files(&page)[0].file.path.as_str(), "b");
    assert_eq!(page.matched(), 1);
}

#[test]
fn zero_width_regex_on_empty_file_is_a_hit_without_a_content_match() {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(identity(1, 1), 0, 1, vec![file("empty", "")])],
        1,
    );
    let page = run(&engine, regex_query("^$", None, CaseMode::Auto));
    assert_eq!(page.matched(), 1);
    // A hit without ranges has no content match.
    assert_eq!(files(&page)[0].content_match, None);
}

#[test]
fn every_projection_pages_without_duplicates_and_rejects_wrong_position() {
    let engine = canonical();
    for result_type in [
        ResultType::FileMatch,
        ResultType::FileName,
        ResultType::Repository,
    ] {
        let mut req = request(&engine, literal_query("client"));
        req.options.result_type = result_type;
        req.options.page_size = 1;
        let mut seen = Vec::new();
        loop {
            let page = engine
                .search(None, req.clone(), Cancellation::default())
                .unwrap();
            assert!(page.execution.complete());
            seen.extend(page.results);
            if page.next.is_none() {
                break;
            }
            req.after = page.next;
        }
        assert_eq!(
            seen.len(),
            if result_type == ResultType::Repository {
                2
            } else {
                5
            }
        );
        req.after = Some(seen[0].position(result_type));
        req.options.result_type = if result_type == ResultType::FileMatch {
            ResultType::FileName
        } else {
            ResultType::FileMatch
        };
        assert!(engine.search(None, req, Cancellation::default()).is_err());
    }
}

#[test]
fn word_boundaries_and_case_select_substring_matches_in_the_reference_order() {
    for needle in ["client", "search", "query", "index", "socket", "stream"] {
        let engine = SearchEngine::new();
        let shard = fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/a.rs", &format!("xx{needle}yy")),
                file("src/b.rs", &format!("HTTP{needle}")),
                file("src/c.rs", needle),
                file("src/d.rs", &needle.to_ascii_uppercase()),
            ],
        );
        install(&engine, std::slice::from_ref(&shard), 1);
        for case_mode in [CaseMode::Auto, CaseMode::Yes, CaseMode::No] {
            let page = run(&engine, literal(needle, case_mode));
            assert!(page.execution.complete());
            let expected: &[&str] = if case_mode == CaseMode::Yes {
                &["src/a.rs", "src/b.rs", "src/c.rs"]
            } else {
                &["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"]
            };
            assert_eq!(page.matched(), expected.len() as u64, "{needle}");
            let mut found = ordered_paths(&page);
            assert_eq!(
                found,
                reference_paths(&[&shard], literal(needle, case_mode), ResultType::FileMatch),
                "{needle} {case_mode:?}",
            );
            found.sort();
            assert_eq!(found, expected, "{needle} {case_mode:?}");
        }
    }
}
