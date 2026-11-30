//! Hand-computed cases of the reference evaluator, each built so that a plausible wrong reading
//! of the documents gives another result: content bytes, branches, negation, token boundaries,
//! declarations, statistics under constraints, identifier phrases, size limits, rounding,
//! repository results, tallies and trait factors.
use crate::support::*;
use std::collections::BTreeMap;

fn limited<'a>(query: &'a PreparedQuery, fixtures: &'a [Fixture]) -> Request<'a> {
    let mut request = request(query, fixtures);
    request.max_file_bytes = 16;
    request
}

#[test]
fn content_regexes_match_bytes_and_empty_matches_count() {
    let byte_regex = |pattern: &str| SearchAst::Regex {
        pattern: pattern.into(),
        field: Some(Field::Content),
        case_mode: CaseMode::Auto,
    };
    let phrase = |text: &str| SearchAst::Literal {
        text: text.into(),
        field: Some(Field::Content),
        case_mode: CaseMode::Auto,
    };
    // In `aéa` the only ASCII non-boundary lies between the two bytes of `é`: a byte regex
    // matches there, at no character boundary. Every position of `a-b` is a boundary.
    assert!(content_matches(&byte_regex("(?-u:\\B)"), "aéa".as_bytes()));
    assert!(!content_matches(&byte_regex("(?-u:\\B)"), b"a-b"));
    // An empty match counts.
    assert!(content_matches(&byte_regex("^$"), b""));
    // Content that is not UTF-8: literal bytes match around the invalid byte; a Unicode `.`
    // does not match it.
    let invalid = b"ab\xffcd";
    assert!(content_matches(&phrase("cd"), invalid));
    assert!(content_matches(&byte_regex("^ab"), invalid));
    assert!(!content_matches(&byte_regex("b.c"), invalid));
    assert!(content_matches(&byte_regex("b.c"), b"ab-cd"));
    // ASCII letters fold, other bytes stay exact.
    assert!(content_matches(&phrase("café"), "CAFé".as_bytes()));
    assert!(!content_matches(&phrase("café"), "CAFÉ".as_bytes()));

    // Through a shard: the file with `é` is the only hit.
    let fixtures = repository(40, vec![vec![file("a.rs", "aéa"), file("b.rs", "a-b")]]);
    let query = prepare(regex("(?-u:\\B)"));
    assert_eq!(hits(&fixtures, &query), expected(&[("a.rs", 1_000_000)]));
}

#[test]
fn a_term_of_a_false_or_branch_still_ranks() {
    let fixtures = repository(
        10,
        vec![vec![
            file("src/a.rs", "retry budget budget\n"),
            file("src/b.rs", "budget\n"),
            file("src/c.rs", "nothing\n"),
        ]],
    );
    // a.rs is a hit by `retry`; its `budget` branch is false, but `budget` is a ranking term.
    let query = prepare(or(vec![
        text("retry"),
        and(vec![text("budget"), literal_query("no such phrase")]),
    ]));
    // N 3, df 2 for budget and 1 for retry: ln 2 and ln 2.5 over their mean, times 2/4 and
    // 1/3: 0.810226.
    assert_eq!(hits(&fixtures, &query), expected(&[("src/a.rs", 810_226)]));
}

#[test]
fn not_excludes_by_path_evidence_and_its_term_has_no_idf_share() {
    let fixtures = repository(
        11,
        vec![vec![
            file("src/budget/retry.rs", "retry\n"),
            file("src/a.rs", "retry\n"),
            file("src/retry.rs", "retry\n"),
            file("src/c.rs", "nothing\n"),
            file("src/d.rs", "nothing\n"),
        ]],
    );
    // `budget` has evidence only in the path of budget/retry.rs, which NOT excludes. df is 3 for
    // retry and 1 for budget; retry is the only ranking term, so its idf ratio is 1.
    let query = prepare(and(vec![text("retry"), not(text("budget"))]));
    assert_eq!(query.ranking_terms().len(), 1);
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/retry.rs", 2_333_333), ("src/a.rs", 333_333)])
    );
}

#[test]
fn evidence_lies_at_token_starts_of_each_field() {
    let fixtures = repository(
        12,
        vec![vec![
            file("src/a.rs", "preretry\n"),
            file("src/b.rs", "preRetry\n"),
            file("src/plain.retry.rs", "nothing\n"),
            file("src/.retry", "nothing\n"),
            file("src/c.rs", "taTata\n"),
        ]],
    );
    let query = prepare(text("retry tata"));
    let [retry, tata] = query.ranking_terms() else {
        panic!("two terms")
    };
    let of = |term, path| evidence(term, &at(&fixtures, 12, path));
    assert_eq!(of(retry, "src/a.rs"), Evidence::default());
    assert_eq!(of(retry, "src/b.rs").count, 1);
    let path_only = Evidence {
        path: true,
        ..Evidence::default()
    };
    // The file field of `plain.retry.rs` is `plain`; that of `.retry` is empty.
    assert_eq!(of(retry, "src/plain.retry.rs"), path_only);
    assert_eq!(of(retry, "src/.retry"), path_only);
    // `taTa` at 0 and `Tata` at 2 overlap and start at two token starts.
    assert_eq!(of(tata, "src/c.rs").count, 2);
    // N 5, df 3 for retry and 1 for tata: idf ratios 0.786 and 1.214. Path evidence of retry
    // (0.786, by position) leads tata's 2/4 (0.607) and retry's 1/3 (0.262).
    let hit_paths: Vec<_> = hits(&fixtures, &query)
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(
        hit_paths.iter().map(String::as_str).collect::<Vec<_>>(),
        ["src/.retry", "src/plain.retry.rs", "src/c.rs", "src/b.rs"]
    );
}

#[test]
fn declared_names_give_evidence_outside_df_and_the_best_definition() {
    let mut declaring = file("src/a.rs", "nothing here\n");
    declaring.symbols = [
        ("RetryPolicyBuilder", SymbolType::Function),
        ("RetryPolicy", SymbolType::Impl),
        ("RetryPolicy", SymbolType::Struct),
        ("RetryPolicy", SymbolType::Class),
    ]
    .iter()
    .map(|(name, kind)| symbol(&declaring, name, *kind, 0, 13))
    .collect();
    let mut implementing = file("src/b.rs", "nothing\n");
    implementing.symbols = vec![symbol(&implementing, "RetryPolicy", SymbolType::Impl, 0, 8)];
    let fixtures = repository(
        13,
        vec![vec![
            declaring,
            implementing,
            file("src/c.rs", "RetryPolicy\n"),
            file("src/d.rs", "timeout\n"),
        ]],
    );
    let query = prepare(text("RetryPolicy timeout"));
    let terms = query.ranking_terms();
    assert_eq!(
        terms.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["timeout", "RetryPolicy"]
    );
    assert_eq!(
        evidence(&terms[1], &at(&fixtures, 13, "src/a.rs")),
        Evidence {
            declared: true,
            definition: 3.0,
            ..Evidence::default()
        }
    );
    // An impl block declares no name.
    assert_eq!(
        evidence(&terms[1], &at(&fixtures, 13, "src/b.rs")),
        Evidence::default()
    );
    // Declared names are not in df: df is 1 for both terms, so both idf ratios are 1.
    assert_eq!(
        statistics(terms, &readers(&fixtures)),
        Statistics {
            files: 4,
            df: vec![1, 1]
        }
    );
    // a.rs: 1.5 + 3.
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("src/a.rs", 4_500_000),
            ("src/c.rs", 333_333),
            ("src/d.rs", 333_333)
        ])
    );
}

#[test]
fn statistics_read_the_shards_a_language_filter_excludes() {
    let fixtures = repository(
        14,
        vec![
            vec![go("a.go", "token\n"), go("b.go", "cache\n")],
            vec![
                file("c.rs", "token\n"),
                file("d.rs", "token\n"),
                file("e.rs", "nothing\n"),
            ],
        ],
    );
    // N 5 over both shards, df 1 for cache and 3 for token: ln 3.5 and ln 2.25 over their mean,
    // a third each. Partition 0 alone would give N 2, df 1 and 1, and 333,333 for both.
    let query = prepare(and(vec![text("token cache"), language("go")]));
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("b.go", 404_699), ("a.go", 261_967)])
    );
}

/// Repository 15: an identifier, the same letters without a token start, an unrelated file and
/// a file over 16 bytes.
fn identifiers() -> Vec<Fixture> {
    repository(
        15,
        vec![vec![
            file("src/a.rs", "RetryPolicy\n"),
            file("src/b.rs", "xretrypolicy\n"),
            file("src/c.rs", "nothing\n"),
            file("src/big.rs", "retry with a longer tail\n"),
        ]],
    )
}

#[test]
fn identifier_phrase_matches_case_insensitively_and_ranks_as_a_symbol() {
    let fixtures = identifiers();
    let query = prepare(literal_query("retrypolicy"));
    let terms = query.ranking_terms();
    assert_eq!(terms.len(), 1);
    assert!(!case_sensitive(&terms[0]));
    // b.rs holds the bytes but no token start of them: a hit of relevance 0.
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/a.rs", 333_333), ("src/b.rs", 0)])
    );
}

#[test]
fn content_regex_under_not_is_unknown_over_the_size_limit_and_a_path_regex_is_not() {
    let fixtures = identifiers();
    // `retry` has evidence in a.rs (`RetryPolicy`) and big.rs: N 4, df 2, one term.
    let content = prepare(and(vec![text("retry"), not(regex("budget"))]));
    assert_eq!(
        truth(&content, &at(&fixtures, 15, "src/big.rs"), 16),
        Truth::Unknown
    );
    assert_eq!(
        ranked(&fixtures, &limited(&content, &fixtures)),
        expected(&[("src/a.rs", 333_333)])
    );
    let path = prepare(and(vec![text("retry"), not(path_regex("budget"))]));
    assert_eq!(
        ranked(&fixtures, &limited(&path, &fixtures)),
        expected(&[("src/a.rs", 333_333), ("src/big.rs", 333_333)])
    );
}

#[test]
fn unequal_scores_of_equal_relevance_order_by_position() {
    // 1422/1424 and 1423/1425 differ by under half a millionth and both round to 998,596.
    let fixtures = repository(
        16,
        vec![vec![
            file("src/a.rs", &"retry ".repeat(1422)),
            file("src/b.rs", &"retry ".repeat(1423)),
        ]],
    );
    let query = prepare(text("retry"));
    let results = search(&request(&query, &fixtures));
    let [a, b] = results.hits() else {
        panic!("two hits")
    };
    assert!(a.score < b.score);
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/a.rs", 998_596), ("src/b.rs", 998_596)])
    );
}

#[test]
fn repository_results_follow_repository_order_whatever_the_reader_order() {
    let mut fixtures = repository(
        20,
        vec![
            vec![file("a.rs", "nothing\n")],
            vec![file("b.rs", "the needle\n")],
        ],
    );
    // Repository 21's only candidate is over 16 bytes, so its phrase is unknown.
    fixtures.extend(repository(
        21,
        vec![vec![file("a.rs", "the needle and a long tail\n")]],
    ));
    fixtures.extend(repository(22, vec![vec![file("a.rs", "the needle\n")]]));
    let query = prepare(literal_query("the needle"));
    let mut request = limited(&query, &fixtures);
    request.result_type = ResultType::Repository;
    request.shards = [3, 1, 2, 0].iter().map(|i| &*fixtures[*i].reader).collect();
    let key = |id: u64| [vec![3], id.to_be_bytes().to_vec()].concat();
    assert_eq!(
        search(&request).repositories(),
        [
            RepositoryHit {
                repository: repo(20),
                key: key(20)
            },
            RepositoryHit {
                repository: repo(22),
                key: key(22)
            },
        ]
    );
}

#[test]
fn tally_counts_languages_over_shards_and_repositories() {
    let mut fixtures = repository(
        30,
        vec![
            vec![go("a.go", "token\n"), file("b.rs", "token\n")],
            vec![
                labelled("c.py", "python", "nothing\n"),
                file("d.rs", "token\n"),
                go("e.go", "nothing\n"),
            ],
        ],
    );
    fixtures.extend(repository(
        31,
        vec![vec![
            labelled("a.py", "python", "token\n"),
            go("b.go", "token\n"),
            file("c.rs", "nothing\n"),
        ]],
    ));
    let query = prepare(or(vec![text("token"), language("python")]));
    assert_eq!(
        tally(
            &query,
            &readers(&fixtures),
            SearchOptions::default().max_file_bytes
        ),
        Tally {
            files: 6,
            repositories: BTreeMap::from([(repo(30), 4), (repo(31), 2)]),
            languages: BTreeMap::from([
                ("go".to_owned(), 2),
                ("python".to_owned(), 2),
                ("rust".to_owned(), 2),
            ]),
        }
    );
}

#[test]
fn trait_factors_stack_and_each_preference_lifts_its_own() {
    let fixtures = repository(
        17,
        vec![vec![
            file("src/a.rs", "zebra\n"),
            file("tests/generated/b.rs", "zebra\n"),
            file("vendor/c.png", "zebra\n"),
            file("tests/d.rs", "zebra\n"),
            file("lib/generated/e.rs", "zebra\n"),
        ]],
    );
    let paths = [
        "src/a.rs",
        "tests/generated/b.rs",
        "vendor/c.png",
        "tests/d.rs",
        "lib/generated/e.rs",
    ];
    let priors = |words: &str| -> Vec<f64> {
        let preference = prepare(text(words)).trait_preference();
        paths
            .iter()
            .map(|p| prior(at(&fixtures, 17, p).traits, preference))
            .collect()
    };
    let vendor_binary = 0.2 * 0.2;
    assert_eq!(priors("zebra"), [1.0, 0.25, vendor_binary, 0.5, 0.5]);
    assert_eq!(priors("zebra tests"), [1.0, 0.5, vendor_binary, 1.0, 0.5]);
    assert_eq!(
        priors("zebra generated"),
        [1.0, 0.5, vendor_binary, 0.5, 1.0]
    );
    assert_eq!(
        priors("zebra tests generated"),
        [1.0, 1.0, vendor_binary, 1.0, 1.0]
    );
    // One term in every file: idf ratio 1 and a third times the prior.
    assert_eq!(
        hits(&fixtures, &prepare(text("zebra"))),
        expected(&[
            ("src/a.rs", 333_333),
            ("lib/generated/e.rs", 166_667),
            ("tests/d.rs", 166_667),
            ("tests/generated/b.rs", 83_333),
            ("vendor/c.png", 13_333),
        ])
    );
}
