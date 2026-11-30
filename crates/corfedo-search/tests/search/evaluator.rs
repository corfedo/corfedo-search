//! The reference evaluator on small fixture repositories. Every expected count, statistic and
//! relevance is derived by hand from the fixture texts; logarithms are written out where `idf`
//! does not reduce to 1.
use crate::support::*;

/// Repository 1 in two partitions. `src/retry.rs` has `retry` twice and `budget` once in its
/// content and `retry` in its path and name; `src/budget.rs` has `budget` in content, path and
/// name; `docs/readme.md` has `retrying`, which `retry` begins; `src/other.rs` has neither.
/// Content lengths: 19, 16, 17 and 8 bytes.
pub(crate) fn retries() -> Vec<Fixture> {
    repository(
        1,
        vec![
            vec![
                file("src/retry.rs", "retry budget\nretry\n"),
                file("src/budget.rs", "let budget = 1;\n"),
            ],
            vec![
                file("docs/readme.md", "retrying is fine\n"),
                file("src/other.rs", "nothing\n"),
            ],
        ],
    )
}

#[test]
fn text_query_counts_evidence_and_ranks_by_the_formula() {
    let fixtures = retries();
    let query = prepare(text("retry budget"));
    let terms = query.ranking_terms();
    assert_eq!(
        terms.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["budget", "retry"]
    );
    let retry_rs = at(&fixtures, 1, "src/retry.rs");
    assert_eq!(
        evidence(&terms[1], &retry_rs),
        Evidence {
            count: 2,
            path: true,
            file: true,
            ..Evidence::default()
        }
    );
    assert_eq!(evidence(&terms[0], &retry_rs).count, 1);
    assert_eq!(
        evidence(&terms[1], &at(&fixtures, 1, "docs/readme.md")).count,
        1
    );
    // N counts the files of both partitions; each term has evidence in two of them, so both
    // idf values are 1.
    assert_eq!(
        statistics(terms, &readers(&fixtures)),
        Statistics {
            files: 4,
            df: vec![2, 2]
        }
    );
    // retry.rs: budget 1/3, retry 2/4 + 1 + 1. budget.rs: 1/3 + 1 + 1. readme.md: 1/3.
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("src/retry.rs", 2_833_333),
            ("src/budget.rs", 2_333_333),
            ("docs/readme.md", 333_333),
        ])
    );
    let counted = tally(
        &query,
        &readers(&fixtures),
        SearchOptions::default().max_file_bytes,
    );
    assert_eq!(counted.files, 3);
    assert_eq!(counted.repositories[&repo(1)], 3);
    assert_eq!(counted.languages["rust"], 3);
}

#[test]
fn phrase_selects_among_text_hits_without_changing_their_scores() {
    let fixtures = retries();
    let query = prepare(and(vec![text("retry budget"), literal_query("= 1")]));
    assert_eq!(query.ranking_terms().len(), 2);
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/budget.rs", 2_333_333)])
    );
}

#[test]
fn or_ranks_every_hit_by_the_ranking_terms_whichever_branch_made_it() {
    let fixtures = retries();
    let query = prepare(or(vec![text("budget"), literal_query("is fine")]));
    // One ranking term, so its idf is 1; readme.md is a hit of the phrase without evidence.
    assert_eq!(query.ranking_terms().len(), 1);
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("src/budget.rs", 2_333_333),
            ("src/retry.rs", 333_333),
            ("docs/readme.md", 0),
        ])
    );
}

#[test]
fn not_excludes_and_its_terms_do_not_rank() {
    let fixtures = retries();
    let query = prepare(and(vec![text("retry"), not(text("budget"))]));
    assert_eq!(query.ranking_terms().len(), 1);
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("docs/readme.md", 333_333)])
    );
    let query = prepare(and(vec![text("retry"), not(literal_query("is fine"))]));
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/retry.rs", 2_500_000)])
    );
}

#[test]
fn regex_without_ranking_terms_orders_by_prior_and_position() {
    let fixtures = retries();
    let query = prepare(regex("retr(y|ies)"));
    assert!(query.ranking_terms().is_empty());
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/retry.rs", 1_000_000), ("docs/readme.md", 1_000_000)])
    );
}

#[test]
fn content_leaves_of_files_over_max_file_bytes_are_unknown() {
    let fixtures = retries();
    let limited = |query: &PreparedQuery| {
        let mut request = request(query, &fixtures);
        request.max_file_bytes = 16;
        ranked(&fixtures, &request)
    };
    let value = |query: &PreparedQuery, path: &str| truth(query, &at(&fixtures, 1, path), 16);
    let (retry_rs, budget_rs, readme) = ("src/retry.rs", "src/budget.rs", "docs/readme.md");

    // AND: unknown beside a true text node, false beside a false one.
    let query = prepare(and(vec![text("budget"), literal_query("retry budget")]));
    assert_eq!(value(&query, retry_rs), Truth::Unknown);
    assert_eq!(value(&query, budget_rs), Truth::False);
    assert_eq!(value(&query, readme), Truth::False);
    assert_eq!(limited(&query), vec![]);
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[("src/retry.rs", 333_333)])
    );

    // OR: a true branch beats an unknown one; unknown beside a false branch.
    let query = prepare(or(vec![text("budget"), literal_query("is fine")]));
    assert_eq!(value(&query, retry_rs), Truth::True);
    assert_eq!(value(&query, readme), Truth::Unknown);
    assert_eq!(
        limited(&query),
        expected(&[("src/budget.rs", 2_333_333), ("src/retry.rs", 333_333)])
    );

    // NOT: unknown stays unknown.
    let query = prepare(and(vec![text("retry"), not(literal_query("is fine"))]));
    assert_eq!(value(&query, retry_rs), Truth::Unknown);
    assert_eq!(value(&query, readme), Truth::Unknown);
    assert_eq!(limited(&query), vec![]);
    let counted = tally(&query, &readers(&fixtures), 16);
    assert_eq!(counted, Tally::default());

    // A text node is decided by evidence whatever the file's size.
    assert_eq!(value(&prepare(text("retry")), retry_rs), Truth::True);
}

/// Repository 2: two Go files and a Rust file with `handler` evidence, and a vendored Go file.
pub(crate) fn handlers() -> Vec<Fixture> {
    repository(
        2,
        vec![vec![
            go("pkg/handler.go", "handler\n"),
            file("src/handler.rs", "handler handler\n"),
            go("tests/handler_test.go", "nothing\n"),
            go("vendor/lib.go", "nothing\n"),
        ]],
    )
}

#[test]
fn language_filter_selects_hits_and_traits_set_the_prior() {
    let fixtures = handlers();
    let language = || SearchAst::Filter(FilterAst::Language("go".into()));
    let query = prepare(and(vec![text("handler"), language()]));
    // `handler` has the form `handl`. N is 4 and df 3, counting the Rust file the filter drops;
    // one term, so idf is 1. handler.go: 1/3 + 1 + 1; handler_test.go: path and name only,
    // halved as a test file.
    assert_eq!(
        statistics(query.ranking_terms(), &readers(&fixtures)),
        Statistics {
            files: 4,
            df: vec![3]
        }
    );
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("pkg/handler.go", 2_333_333),
            ("tests/handler_test.go", 1_000_000)
        ])
    );
    let counted = tally(
        &query,
        &readers(&fixtures),
        SearchOptions::default().max_file_bytes,
    );
    assert_eq!(counted.files, 2);
    assert_eq!(counted.languages.len(), 1);
    assert_eq!(counted.languages["go"], 2);

    // Without ranking terms the sum is 1: test files score half, vendored files a fifth.
    let query = prepare(language());
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("pkg/handler.go", 1_000_000),
            ("tests/handler_test.go", 500_000),
            ("vendor/lib.go", 200_000),
        ])
    );
}

/// Repository 3: `parser` in four directories and two files without it.
pub(crate) fn parsers() -> Vec<Fixture> {
    repository(
        3,
        vec![vec![
            file("a/parser.rs", "parser\n"),
            file("b/parser.rs", "parser\n"),
            file("c/parser.rs", "parser\n"),
            file("parser.rs", "parser\n"),
            file("a/empty.rs", "empty\n"),
            file("c/empty.rs", "empty\n"),
        ]],
    )
}

#[test]
fn module_rank_multiplies_the_score_and_breaks_ties() {
    let fixtures = parsers();
    let query = prepare(or(vec![text("parser config"), regex("^empty")]));
    assert_eq!(query.module_text(), "parser config");
    let mut request = request(&query, &fixtures);
    request.modules = vec![module(3, "c"), module(3, "a"), module(3, ".")];
    // N 6; df 0 for `config`, 4 for `parser`; the mean runs over both terms.
    let idf = 2.2f64.ln() / ((7f64.ln() + 2.2f64.ln()) / 2.0);
    let base = idf * (1.0 / 3.0 + 1.0 + 1.0);
    let results = search(&request);
    let ranks: Vec<_> = results
        .hits()
        .iter()
        .map(|h| (path(&fixtures, &h.position), h.relevance, h.module_rank))
        .collect();
    assert_eq!(
        ranks,
        [
            ("c/parser.rs", rounded(base * 1.5), 0),
            ("a/parser.rs", rounded(base * 1.375), 1),
            ("parser.rs", rounded(base * 1.3), 2),
            ("b/parser.rs", rounded(base), 100),
            // Relevance 0 in both, so the module rank orders them.
            ("c/empty.rs", 0, 0),
            ("a/empty.rs", 0, 1),
        ]
        .map(|(p, r, m)| (p.to_owned(), r, m))
    );

    // A module after the first 100 gives no rank.
    request.modules = (0..100)
        .map(|i| module(3, &format!("other{i}")))
        .chain([module(3, "c")])
        .collect();
    assert!(search(&request).hits().iter().all(|h| h.module_rank == 100));

    // A lookup of one word has no module text, so the ranking does not apply: equal scores
    // order by position.
    let query = prepare(text("parser"));
    assert_eq!(query.module_text(), "");
    let mut request = crate::support::request(&query, &fixtures);
    request.modules = vec![module(3, "c")];
    assert_eq!(
        ranked(&fixtures, &request),
        expected(&[
            ("a/parser.rs", 2_333_333),
            ("b/parser.rs", 2_333_333),
            ("c/parser.rs", 2_333_333),
            ("parser.rs", 2_333_333),
        ])
    );
}

#[test]
fn request_terms_weigh_a_fifth_of_topic_terms() {
    let fixtures = repository(
        4,
        vec![vec![
            file("src/a.rs", "handling\n"),
            file("src/b.rs", "retry\n"),
            file("src/c.rs", "nothing\n"),
        ]],
    );
    let query = prepare(text("retry budget handling"));
    let roles: Vec<_> = query
        .ranking_terms()
        .iter()
        .map(|t| (t.text.as_str(), weight(t)))
        .collect();
    assert_eq!(roles, [("budget", 1.0), ("handling", 0.2), ("retry", 1.0)]);
    // N 3; df 0, 1 and 1.
    let mean = (4f64.ln() + 2.5f64.ln() + 2.5f64.ln()) / 3.0;
    let idf = 2.5f64.ln() / mean;
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("src/b.rs", rounded(idf / 3.0)),
            ("src/a.rs", rounded(0.2 * idf / 3.0)),
        ])
    );
}

#[test]
fn symbol_term_with_uppercase_matches_content_and_names_by_case() {
    let mut defined = file("src/RetryPolicy.rs", "RetryPolicy\n");
    defined.symbols = vec![symbol(&defined, "RetryPolicy", SymbolType::Class, 0, 12)];
    let mut lower = file("src/retrypolicy.rs", "retrypolicy\n");
    lower.symbols = vec![symbol(&lower, "retrypolicy", SymbolType::Struct, 0, 12)];
    let fixtures = repository(
        5,
        vec![vec![
            defined,
            lower,
            file("src/x.rs", "use RetryPolicyBuilder; retrypolicy\n"),
            file("src/y.rs", "nothing\n"),
        ]],
    );
    let query = prepare(text("RetryPolicy"));
    let term = &query.ranking_terms()[0];
    assert!(case_sensitive(term));
    assert_eq!(
        evidence(term, &at(&fixtures, 5, "src/RetryPolicy.rs")),
        Evidence {
            count: 1,
            declared: true,
            definition: 3.0,
            path: true,
            file: true,
        }
    );
    // Paths and file names fold case; content and the declared name do not.
    assert_eq!(
        evidence(term, &at(&fixtures, 5, "src/retrypolicy.rs")),
        Evidence {
            path: true,
            file: true,
            ..Evidence::default()
        }
    );
    // N 4, df 3, one term. RetryPolicy.rs: 1/3 + 1.5 + 3 + 1 + 1; retrypolicy.rs: 1 + 1;
    // x.rs: one occurrence, at the start of `RetryPolicyBuilder`.
    assert_eq!(
        hits(&fixtures, &query),
        expected(&[
            ("src/RetryPolicy.rs", 6_833_333),
            ("src/retrypolicy.rs", 2_000_000),
            ("src/x.rs", 333_333),
        ])
    );

    // The lowercase word folds case everywhere and has no definition.
    let query = prepare(text("retrypolicy"));
    let term = &query.ranking_terms()[0];
    assert!(!case_sensitive(term));
    assert_eq!(evidence(term, &at(&fixtures, 5, "src/x.rs")).count, 2);
    assert_eq!(
        evidence(term, &at(&fixtures, 5, "src/RetryPolicy.rs")),
        Evidence {
            count: 1,
            declared: true,
            path: true,
            file: true,
            ..Evidence::default()
        }
    );
}

/// Repository 6 with `token` in two of four files and `cache` in one; repository 7 with both in
/// one of two files.
pub(crate) fn caches() -> Vec<Fixture> {
    [
        repository(
            6,
            vec![vec![
                file("a.rs", "token\n"),
                file("b.rs", "token\n"),
                file("c.rs", "cache\n"),
                file("d.rs", "nothing\n"),
            ]],
        ),
        repository(
            7,
            vec![vec![
                file("a.rs", "token cache\n"),
                file("b.rs", "nothing\n"),
            ]],
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[test]
fn statistics_are_per_repository() {
    let fixtures = caches();
    let query = prepare(text("token cache"));
    let terms = query.ranking_terms();
    assert_eq!(
        terms.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["cache", "token"]
    );
    let shards = by_repository(&readers(&fixtures));
    assert_eq!(
        statistics(terms, &shards[&repo(6)]),
        Statistics {
            files: 4,
            df: vec![1, 2]
        }
    );
    assert_eq!(
        statistics(terms, &shards[&repo(7)]),
        Statistics {
            files: 2,
            df: vec![1, 1]
        }
    );
    // Repository 6: idf ln 3 and ln 7/3 over their mean. Repository 7: both idf 1, so its file
    // scores 1/3 + 1/3.
    let mean = (3f64.ln() + (7.0f64 / 3.0).ln()) / 2.0;
    let (cache, token) = (3f64.ln() / mean, (7.0f64 / 3.0).ln() / mean);
    let ranked: Vec<_> = search(&request(&query, &fixtures))
        .hits()
        .iter()
        .map(|h| {
            (
                h.position.repository_id.get(),
                path(&fixtures, &h.position),
                h.relevance,
            )
        })
        .collect();
    assert_eq!(
        ranked,
        [
            (7, "a.rs", 666_667),
            (6, "c.rs", rounded(cache / 3.0)),
            (6, "a.rs", rounded(token / 3.0)),
            (6, "b.rs", rounded(token / 3.0)),
        ]
        .map(|(r, p, v)| (r, p.to_owned(), v))
    );
    assert_eq!(rounded(cache / 3.0), 376_383);
    assert_eq!(rounded(token / 3.0), 290_283);

    let counted = tally(
        &query,
        &readers(&fixtures),
        SearchOptions::default().max_file_bytes,
    );
    assert_eq!(counted.files, 4);
    assert_eq!(
        counted.repositories.into_iter().collect::<Vec<_>>(),
        [(repo(6), 3), (repo(7), 1)]
    );
}

#[test]
fn repository_results_list_repositories_with_a_hit_in_repository_order() {
    let fixtures = caches();
    let repositories = |query: &PreparedQuery| {
        let mut request = request(query, &fixtures);
        request.result_type = ResultType::Repository;
        search(&request)
            .repositories()
            .iter()
            .map(|r| r.repository)
            .collect::<Vec<_>>()
    };
    assert_eq!(repositories(&prepare(text("cache"))), [repo(6), repo(7)]);
    assert_eq!(
        repositories(&prepare(and(vec![
            text("cache"),
            literal_query("token cache")
        ]))),
        [repo(7)]
    );
}

#[test]
fn order_keys_have_the_ranked_layout_under_their_projection() {
    assert_eq!(corfedo_search::order::FILE_MATCH, FILE_MATCH);
    assert_eq!(corfedo_search::order::FILE_NAME, FILE_NAME);
    let fixtures: Vec<_> = retries().into_iter().chain(caches()).collect();
    let query = prepare(text("retry budget token"));
    let files = search(&request(&query, &fixtures));
    assert_eq!(files.hits().len(), 6);
    for hit in files.hits() {
        assert_eq!(hit.key.len(), KEY_LEN);
        let parsed = corfedo_search::order::parse_ranked(FILE_MATCH, &hit.key).unwrap();
        assert_eq!(parsed.relevance, hit.relevance);
        assert_eq!(parsed.module_rank, hit.module_rank);
        assert_eq!(parsed.identity.file, hit.position);
    }
    let mut names = request(&query, &fixtures);
    names.result_type = ResultType::FileName;
    let names = search(&names);
    assert_eq!(names.hits().len(), files.hits().len());
    for (name, file) in names.hits().iter().zip(files.hits()) {
        assert_eq!(name.key[0], FILE_NAME);
        assert_eq!(name.key[1..], file.key[1..]);
    }
}
