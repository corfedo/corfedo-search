//! The content match of the search's file-match hits. Its ranges equal, before truncation,
//! those the reference computes by direct scans on the hand-built fixtures and on seeded random
//! corpora and trees: the token starts of the ranking terms' content forms, the occurrences of
//! the true content phrases and regexes and the names of the declarations that true symbol-name
//! leaves match, outside a negation, merged. Hand-computed cases pin the merging of overlapping
//! ranges, truncation by tier, the order of chunks by tier, the inside-declaration tier of a
//! match on a later line of a declaration whose name it is in and the tiers of matches on a line
//! of declarations that end on it, a hit over the size limit and a
//! file-name hit without content data, and a stop while a hit is rendered: no progress for the
//! first hit, the page so far with `next` at the last committed hit for a later one. The
//! occurrences of many terms in one large hit cost about one unit per content byte, and the
//! tiers of a hit after many declarations on one line about one unit per declaration. A hit with
//! more than 65,536 captured ranges and term occurrences renders the first 65,536 of them
//! together, as the reference does, without and with workers and with less work than a capture
//! or a term scan that read the whole file; a hit of exactly 65,536 ranges keeps its last one and a hit of one more leaves it
//! out. The cut counts distinct ranges before overlapping ones merge, so it can fall between two
//! ranges with one start, and a range both captured and a term occurrence counts once.
use crate::common::{Seed, symbol};
use crate::engine::random_corpus;
use crate::files::{
    Corpus, UNBOUNDED, file_hits, next_rank, options, rendered_units, row_bytes, stopped,
};
use crate::planner::random_tree;
use crate::support::*;
use corfedo_query::SymbolNameMatcher;
use corfedo_search::{SearchError, SearchHit, SearchPosition};
use corfedo_shard::ShardReader;

/// What the comparisons covered.
#[derive(Default, Debug)]
struct Coverage {
    /// Hits compared, and those with ranges, with ranges from the plan's capture (a phrase, a
    /// regex or a symbol-name leaf true outside a negation), with truncated ranges, and over the
    /// size limit.
    hits: usize,
    ranged: usize,
    captured: usize,
    truncated: usize,
    over_limit: usize,
}

/// Whether `ast` has a content phrase or regex or a symbol-name leaf outside a negation.
fn captures(ast: &SearchAst) -> bool {
    match ast {
        SearchAst::And(c) | SearchAst::Or(c) => c.iter().any(captures),
        SearchAst::Literal {
            field: None | Some(Field::Content | Field::SymbolName),
            ..
        }
        | SearchAst::Regex {
            field: None | Some(Field::Content | Field::SymbolName),
            ..
        }
        | SearchAst::Filter(FilterAst::SymbolName(_) | FilterAst::Symbol { .. }) => true,
        _ => false,
    }
}

/// The reader of the pinned shard of `corpus` at `position`.
fn reader<'c>(corpus: &'c Corpus, position: &FilePosition) -> &'c ShardReader {
    &corpus
        .pinned()
        .into_iter()
        .find(|f| {
            f.reference.content().repository_id == position.repository_id
                && f.reference.partition().unwrap().ordinal() == position.partition
        })
        .unwrap()
        .reader
}

fn pairs(hit: &SearchHit) -> Vec<(u64, u64)> {
    hit.content_match.as_ref().map_or(vec![], |c| {
        c.ranges.iter().map(|r| (r.start(), r.end())).collect()
    })
}

/// Follows `next` for `query` over `corpus` with `options` and compares every hit's ranges with
/// the reference: equal when the hit's ranges are not truncated, otherwise `max_ranges_per_hit`
/// of them.
fn compare(
    corpus: &Corpus,
    query: &PreparedQuery,
    options: SearchOptions,
    case: &str,
    coverage: &mut Coverage,
) {
    let mut after: Option<SearchPosition> = None;
    loop {
        let page = corpus.search(query, options, UNBOUNDED, after).unwrap();
        for hit in file_hits(&page) {
            let position = hit.rank.identity.file;
            let reader = reader(corpus, &position);
            let expected = ranges(query, reader, position.file_ordinal, options.max_file_bytes);
            let got = pairs(hit);
            let over =
                reader.file(position.file_ordinal).content_len() as usize > options.max_file_bytes;
            coverage.hits += 1;
            coverage.over_limit += usize::from(over);
            coverage.ranged += usize::from(!got.is_empty());
            coverage.captured += usize::from(!got.is_empty() && captures(query.ast()));
            match &hit.content_match {
                None => assert!(
                    expected.is_empty(),
                    "{case}: {} {expected:?}",
                    hit.file.path.as_str()
                ),
                Some(content) if content.ranges_truncated => {
                    coverage.truncated += 1;
                    assert_eq!(got.len(), options.max_ranges_per_hit, "{case}");
                    assert!(got.iter().all(|r| expected.contains(r)), "{case}");
                }
                Some(content) => {
                    assert_eq!(got, expected, "{case}: {}", hit.file.path.as_str());
                    assert!(!content.chunks.is_empty(), "{case}: an excerpt");
                }
            }
        }
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
}

#[test]
fn ranges_equal_the_reference_on_the_hand_built_fixtures() {
    use crate::evaluator::{caches, handlers, parsers, retries};
    let mut seed = Seed(0x4e2d);
    let cases: Vec<(Vec<Fixture>, Vec<SearchAst>)> = vec![
        (
            retries(),
            vec![
                text("retry budget"),
                or(vec![text("budget"), literal_query("is fine")]),
                and(vec![text("retry"), not(text("budget"))]),
                and(vec![text("budget"), literal_query("retry budget")]),
                and(vec![text("retrying"), not(literal_query("fine"))]),
                regex("retr(y|ies)"),
                or(vec![regex("dget"), literal_query("ying")]),
            ],
        ),
        (
            handlers(),
            vec![
                and(vec![text("handler"), language("go")]),
                and(vec![literal_query("andl"), not(language("go"))]),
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
    for (i, (fixtures, queries)) in cases.into_iter().enumerate() {
        let corpus = Corpus::new(fixtures, &mut seed, true);
        for (j, ast) in queries.iter().enumerate() {
            for limit in [8, SearchOptions::default().max_file_bytes] {
                let mut options = options(ResultType::FileMatch, 2, limit);
                options.max_ranges_per_hit = 256;
                let case = format!("fixture {i} query {j} limit {limit}");
                compare(
                    &corpus,
                    &prepare(ast.clone()),
                    options,
                    &case,
                    &mut coverage,
                );
            }
        }
    }
    assert!(
        coverage.ranged > 10 && coverage.captured > 3 && coverage.over_limit > 3,
        "{coverage:?}"
    );
}

#[test]
fn ranges_equal_the_reference_on_random_corpora_and_trees() {
    let mut seed = Seed(0x7a49e5);
    let mut coverage = Coverage::default();
    let mut trees = 0;
    for corpus in 0..16 {
        let served = Corpus::new(random_corpus(&mut seed), &mut seed, corpus % 4 != 3);
        // Most random files are longer than the small limit.
        let limit = [24, SearchOptions::default().max_file_bytes][corpus % 2];
        for q in 0..16 {
            let ast = random_tree(&mut seed, 3);
            let Ok(query) = PreparedQuery::new(ast.clone()) else {
                continue;
            };
            let mut options = options(ResultType::FileMatch, 5, limit);
            // Small enough for some hits to be truncated.
            options.max_ranges_per_hit = [2, 256][q % 2];
            let case = format!("corpus {corpus} query {q} limit {limit} {ast:?}");
            compare(&served, &query, options, &case, &mut coverage);
            trees += 1;
        }
    }
    assert!(
        trees > 200
            && coverage.ranged > 500
            && coverage.captured > 200
            && coverage.truncated > 20
            && coverage.over_limit > 100,
        "{trees} trees, {coverage:?}"
    );
}

/// The first page of `query` over one repository of `files` with `options`.
fn first_page(
    files: Vec<FileInput>,
    query: &PreparedQuery,
    options: SearchOptions,
) -> (Corpus, Vec<SearchHit>) {
    let corpus = Corpus::served(repository(1, vec![files]));
    let page = corpus.search(query, options, UNBOUNDED, None).unwrap();
    let hits = file_hits(&page).into_iter().cloned().collect();
    (corpus, hits)
}

#[test]
fn overlapping_ranges_merge_and_touching_ones_stay_apart() {
    let max = SearchOptions::default().max_file_bytes;
    // `retry` at 0 and the phrase `try_b` at 2 overlap; `budget` at 6 overlaps the phrase.
    // In `retryBudget` the forms touch at the token start 5.
    let query = prepare(and(vec![text("retry budget"), literal_query("try_b")]));
    let (_, hits) = first_page(
        vec![file("a.rs", "retry_budget retryBudget\n")],
        &query,
        options(ResultType::FileMatch, 5, max),
    );
    assert_eq!(pairs(&hits[0]), [(0, 12), (13, 18), (18, 24)]);
    // Overlapping occurrences of one form at token starts are each a range: `tata` at 0 and 2
    // of `taTata`.
    let query = prepare(text("tata"));
    let (corpus, hits) = first_page(
        vec![file("a.rs", "taTata\n")],
        &query,
        options(ResultType::FileMatch, 5, max),
    );
    assert_eq!(pairs(&hits[0]), [(0, 6)]);
    let reader = reader(&corpus, &hits[0].rank.identity.file);
    assert_eq!(ranges(&query, reader, 0, max), [(0, 6)]);
}

/// An identifier literal's capture holds the token-start occurrences of its term, so the search
/// renders them without the term scan. Where two occurrences of the literal can overlap, the
/// capture gives the leftmost without overlap and the term scan adds the one at a token start
/// inside another: in `statuStatus`, `status` at 4 (captured) and at 9. The ranges equal the
/// reference in every case and case mode.
#[test]
fn identifier_literals_render_the_occurrences_of_their_terms() {
    let max = SearchOptions::default().max_file_bytes;
    let content = "let statuStatus = status;\nparse_header(x); ParseHeader parse_headers\n";
    let cases = [
        ("status", CaseMode::No, vec![(4, 15), (18, 24)]),
        ("parse_header", CaseMode::No, vec![(26, 38), (55, 67)]),
        ("parse_header", CaseMode::Yes, vec![(26, 38), (55, 67)]),
        ("ParseHeader", CaseMode::Auto, vec![(43, 54)]),
        ("Parse_Header", CaseMode::No, vec![(26, 38), (55, 67)]),
    ];
    for (text, case_mode, expected) in cases {
        let query = prepare(SearchAst::Literal {
            text: text.into(),
            field: None,
            case_mode,
        });
        let (corpus, hits) = first_page(
            vec![file("a.rs", content)],
            &query,
            options(ResultType::FileMatch, 5, max),
        );
        assert_eq!(pairs(&hits[0]), expected, "{text} {case_mode:?}");
        let reader = reader(&corpus, &hits[0].rank.identity.file);
        assert_eq!(
            ranges(&query, reader, 0, max),
            expected,
            "{text} {case_mode:?}"
        );
    }
}

/// A file with `retry` outside a declaration (line 0), on the first line of the declaration
/// `retry_policy` (line 7) and inside it (line 14), the lines far enough apart to be separate
/// chunks.
fn tiered() -> FileInput {
    let filler = "x\n".repeat(6);
    let content = format!(
        "retry outside\n{filler}fn retry_policy() {{\n{}    retry();\n}}\n",
        "  x\n".repeat(6)
    );
    let mut input = file("src/tiers.rs", &content);
    let start = content.find("fn retry_policy").unwrap() as u32;
    input.symbols.push(symbol(
        &input,
        "retry_policy",
        SymbolType::Function,
        start,
        content.len() as u32,
    ));
    input
}

#[test]
fn truncation_keeps_the_best_tiers_and_chunks_come_by_tier() {
    let query = prepare(text("retry"));
    let content = tiered().content;
    let content = std::str::from_utf8(&content).unwrap().to_owned();
    let at = |needle: &str| content.find(needle).unwrap() as u64;
    let outside = (0, 5);
    let first_line = (at("retry_policy"), at("retry_policy") + 5);
    let inside = (at("retry();"), at("retry();") + 5);
    let line = |c: &corfedo_search::chunks::Chunk| {
        content[..c.range.start() as usize].matches('\n').count()
    };
    for (max_ranges, ranges, truncated) in [
        (3, vec![outside, first_line, inside], false),
        (2, vec![first_line, inside], true),
        (1, vec![first_line], true),
    ] {
        let mut options = options(
            ResultType::FileMatch,
            1,
            SearchOptions::default().max_file_bytes,
        );
        options.max_ranges_per_hit = max_ranges;
        let (_, hits) = first_page(vec![tiered()], &query, options);
        let content_match = hits[0].content_match.as_ref().unwrap();
        assert_eq!(pairs(&hits[0]), ranges, "{max_ranges} ranges");
        assert_eq!(content_match.ranges_truncated, truncated);
        assert_eq!(content_match.chunks_truncated, truncated);
        // Chunks of the declaration's first line, then inside it, then outside.
        let lines: Vec<usize> = content_match.chunks.iter().map(line).collect();
        let expected: Vec<usize> = [(first_line, 5), (inside, 12), (outside, 0)]
            .into_iter()
            .filter(|(r, _)| ranges.contains(r))
            .map(|(_, l)| l)
            .collect();
        assert_eq!(lines, expected, "{max_ranges} ranges");
    }
}

#[test]
fn a_hit_over_the_size_limit_and_a_file_name_hit_have_no_content_data() {
    let query = prepare(text("retry"));
    let files = || {
        vec![
            file("a/retry.rs", "retry\n"),
            file("b/long.rs", "retry and a longer line\n"),
        ]
    };
    let (_, hits) = first_page(files(), &query, options(ResultType::FileMatch, 5, 8));
    let by_path = |path: &str| hits.iter().find(|h| h.file.path.as_str() == path).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(pairs(by_path("a/retry.rs")), [(0, 5)]);
    assert!(by_path("b/long.rs").content_match.is_none());
    let (_, hits) = first_page(
        files(),
        &query,
        options(
            ResultType::FileName,
            5,
            SearchOptions::default().max_file_bytes,
        ),
    );
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|h| h.content_match.is_none()));
    // A symbol-name leaf captures the declaration's name; a path filter and a language filter
    // give no ranges of their own.
    let mut declared = file("src/policy.go", "type RetryPolicy struct {}\n");
    declared.language = "go".into();
    let start = 5;
    declared.symbols.push(symbol(
        &declared,
        "RetryPolicy",
        SymbolType::Struct,
        start,
        declared.content.len() as u32,
    ));
    let query = prepare(and(vec![
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Contains {
            text: "Policy".into(),
            case_mode: CaseMode::Auto,
        })),
        language("go"),
    ]));
    let (_, hits) = first_page(
        vec![declared],
        &query,
        options(
            ResultType::FileMatch,
            5,
            SearchOptions::default().max_file_bytes,
        ),
    );
    // The fixture's name range is the declaration's first character.
    assert_eq!(pairs(&hits[0]), [(5, 6)]);
}

#[test]
fn a_stop_while_a_hit_is_rendered_leaves_it_uncommitted() {
    let query = prepare(text("retry"));
    let corpus = Corpus::served(repository(
        1,
        vec![vec![
            file("a/retry.rs", "retry retry\n"),
            file("b/retry.rs", "retry\n"),
        ]],
    ));
    let max = SearchOptions::default().max_file_bytes;
    // The candidate sets are exact: after the pass a search renders and adds hits only. One unit
    // short of the work up to the first row, the first rendering stops: no progress.
    let one = options(ResultType::FileMatch, 1, max);
    let full = corpus.search(&query, one, UNBOUNDED, None).unwrap();
    let first = file_hits(&full)[0].clone();
    let units = full.execution.work_units - row_bytes(&first) as u64 - 1;
    match corpus.search(&query, one, units, None) {
        Err(SearchError::NoProgress(stop)) => {
            assert!(stop.execution.work_units < units);
        }
        other => panic!("{other:?}"),
    }
    // The second rendering stops: the page holds the first hit and `next` is its rank.
    let two = options(ResultType::FileMatch, 2, max);
    let full = corpus.search(&query, two, UNBOUNDED, None).unwrap();
    let hits = file_hits(&full);
    assert_eq!(hits.len(), 2);
    let units = full.execution.work_units - row_bytes(hits[1]) as u64 - 1;
    let page = corpus.search(&query, two, units, None).unwrap();
    assert!(stopped(&page));
    assert_eq!(file_hits(&page), [&first]);
    assert_eq!(next_rank(&page), Some(first.rank.clone()));
    assert!(page.execution.work_units < units);
}

#[test]
fn a_hit_truncated_by_ranges_and_snippet_bytes_keeps_its_best_ranges_and_lines() {
    // Lines and their bytes:
    //   0 `retry outside\n`        0..14
    //   1 `x\n`                   14..16
    //   2 `x\n`                   16..18
    //   3 `x\n`                   18..20
    //   4 `fn retry_policy() {\n` 20..40   the declaration `retry_policy` spans lines 4 to 6
    //   5 `  retry();\n`          40..51
    //   6 `}\n`                   51..53
    //   7 `retry again\n`         53..65
    let content = "retry outside\nx\nx\nx\nfn retry_policy() {\n  retry();\n}\nretry again\n";
    let mut input = file("src/tiers.rs", content);
    input
        .symbols
        .push(symbol(&input, "retry_policy", SymbolType::Function, 20, 53));
    // `retry` begins at four token starts: 0..5 outside a declaration (tier 2), 23..28 on the
    // declaration's first line inside its name (tier 0), 42..47 inside it (tier 1) and 53..58
    // after it (tier 2). Three ranges are kept: tiers 0 and 1 whole and the first range of tier
    // 2 in file order, 0..5; 53..58 is dropped.
    let mut options = options(
        ResultType::FileMatch,
        1,
        SearchOptions::default().max_file_bytes,
    );
    options.max_ranges_per_hit = 3;
    // The match lines 0, 4 and 5 take 14 + 20 + 11 = 45 of the 50 snippet bytes. Context then
    // grows by one line per side while it fits: line 1 after line 0 (2 bytes) and line 3 before
    // line 4 (2 bytes) fit, leaving 1; line 6 after line 5, and at the second distance line 2,
    // do not, so the excerpt is cut. Chunks come by their best range's tier: 18..51 (lines 3 to
    // 5, tier 0) before 0..16 (lines 0 and 1, tier 2).
    options.snippet_bytes = 50;
    let (_, hits) = first_page(vec![input], &prepare(text("retry")), options);
    let content_match = hits[0].content_match.as_ref().unwrap();
    assert_eq!(pairs(&hits[0]), [(0, 5), (23, 28), (42, 47)]);
    assert!(content_match.ranges_truncated);
    let chunks: Vec<(u64, u64)> = content_match
        .chunks
        .iter()
        .map(|c| (c.range.start(), c.range.end()))
        .collect();
    assert_eq!(chunks, [(18, 51), (0, 16)]);
    assert_eq!(
        content_match.chunks[0].content,
        "x\nfn retry_policy() {\n  retry();\n"
    );
    assert_eq!(content_match.chunks[1].content, "retry outside\nx\n");
    assert!(content_match.chunks_truncated);
}

#[test]
fn the_occurrences_of_many_terms_cost_a_fraction_of_a_scan_per_term() {
    const WORDS: [&str; 20] = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
        "juliet", "kilo", "lima", "mike", "november", "oscar", "papa", "quebec", "romeo", "sierra",
        "tango",
    ];
    // Every word on the first and the last line around about 64 KiB of lines without them.
    let words = WORDS.join(" ");
    let filler = "    let value = compute(input, &mut state);\n".repeat(1500);
    let content = format!("{words}\n{filler}{words}\n");
    let len = content.len() as u64;
    let max = SearchOptions::default().max_file_bytes;
    let mut options = options(ResultType::FileMatch, 1, max);
    options.max_ranges_per_hit = 256;
    for terms in [2, 20] {
        let query = prepare(text(&WORDS[..terms].join(" ")));
        let (corpus, hits) = first_page(vec![file("src/big.rs", &content)], &query, options);
        let position = hits[0].rank.identity.file;
        let reader = reader(&corpus, &position);
        let expected = ranges(&query, reader, position.file_ordinal, max);
        assert_eq!(pairs(&hits[0]), expected, "{terms} terms");
        assert_eq!(expected.len(), 2 * terms, "{terms} terms");
        // The rendering, the content-match bytes of the row included: one unit per content byte
        // and one per 64 bytes for each further form searched (about 1.35 per byte for 20
        // terms), one per form match, and a bounded rest per range and for the chunks. A unit
        // per byte for each form would cost `terms` units per byte.
        let units = rendered_units(&corpus, &query, "src/big.rs");
        assert!(units >= len, "{terms} terms: {units} units, {len} bytes");
        assert!(
            units < len + len / 2,
            "{terms} terms: {units} units, {len} bytes"
        );
    }
}

#[test]
fn a_match_past_a_declarations_first_line_or_its_end_is_not_on_its_first_line() {
    use crate::inputs::declared;
    // `later.rs`: `retry` inside `other` (tier 1), in the name `retry_policy` on its first line
    // (tier 0), and in calls of `retry_policy` on its later lines, inside it (tier 1) although
    // the name contains them.
    let later = "fn other() {\n    retry();\n}\nfn retry_policy() {\n    retry_policy();\n    retry_policy_again();\n}\n";
    // `same.rs`: `retry` inside `first` (tier 1), then on one line the name of `retry`, which
    // ends on it (tier 0), the call inside `other`, which starts on that line after it (tier 1),
    // and a match after both, on the first line of `retry` but outside it (tier 2).
    let same = "fn first() {\n    retry();\n}\nfn retry() {} fn other() { retry(); } retry\n";
    let files = || {
        vec![
            declared(
                "src/later.rs",
                later,
                &[
                    ("other", SymbolType::Function, "fn other", "}"),
                    (
                        "retry_policy",
                        SymbolType::Function,
                        "fn retry_policy",
                        "\n}",
                    ),
                ],
            ),
            declared(
                "src/same.rs",
                same,
                &[
                    ("first", SymbolType::Function, "fn first", "}"),
                    ("retry", SymbolType::Function, "fn retry", "{}"),
                    ("other", SymbolType::Function, "fn other() {", "}"),
                ],
            ),
        ]
    };
    let occurrences = |content: &str| -> Vec<(u64, u64)> {
        content
            .match_indices("retry")
            .map(|(i, _)| (i as u64, i as u64 + 5))
            .collect()
    };
    let later_ranges = occurrences(later);
    let same_ranges = occurrences(same);
    assert_eq!((later_ranges.len(), same_ranges.len()), (4, 4));
    let pick = |ranges: &[(u64, u64)], at: &[usize]| -> Vec<(u64, u64)> {
        at.iter().map(|i| ranges[*i]).collect()
    };
    let query = prepare(text("retry"));
    let max = SearchOptions::default().max_file_bytes;
    // Tiers in file order: later.rs 1, 0, 1, 1; same.rs 1, 0, 1, 2.
    for (max_ranges, later_kept, same_kept) in [
        (1, vec![1], vec![1]),
        (2, vec![0, 1], vec![0, 1]),
        (3, vec![0, 1, 2], vec![0, 1, 2]),
        (4, vec![0, 1, 2, 3], vec![0, 1, 2, 3]),
    ] {
        let mut options = options(ResultType::FileMatch, 5, max);
        options.max_ranges_per_hit = max_ranges;
        let (corpus, hits) = first_page(files(), &query, options);
        assert_eq!(hits.len(), 2);
        for (path, ranges, kept) in [
            ("src/later.rs", &later_ranges, later_kept),
            ("src/same.rs", &same_ranges, same_kept),
        ] {
            let hit = hits.iter().find(|h| h.file.path.as_str() == path).unwrap();
            assert_eq!(
                pairs(hit),
                pick(ranges, &kept),
                "{path} {max_ranges} ranges"
            );
            let position = hit.rank.identity.file;
            let reader = reader(&corpus, &position);
            let all = crate::support::ranges(&query, reader, position.file_ordinal, max);
            assert_eq!(&all, ranges, "{path}");
            assert_eq!(
                pairs(hit),
                kept_ranges(reader, position.file_ordinal, &all, max_ranges),
                "{path} {max_ranges} ranges"
            );
        }
    }
}

/// A file of one long line of `count` declarations `fn f{k}() {}` followed by `retry`, a hit of
/// `retry` outside every declaration at the end of their first line.
fn long_line(path: &str, count: usize) -> FileInput {
    let mut line = String::new();
    let mut spans = vec![];
    for k in 0..count {
        let start = line.len() as u32;
        line.push_str(&format!("fn f{k}() {{}}"));
        spans.push((format!("f{k}"), start, line.len() as u32));
        line.push(' ');
    }
    line.push_str("retry\n");
    let mut input = file(path, &line);
    for (name, start, end) in spans {
        let declaration = symbol(&input, &name, SymbolType::Function, start, end);
        input.symbols.push(declaration);
    }
    input
}

#[test]
fn the_tiers_of_a_hit_after_many_declarations_on_one_line_cost_their_count() {
    const DECLARATIONS: usize = 2000;
    let query = prepare(text("retry"));
    let max = SearchOptions::default().max_file_bytes;
    let long = long_line("b/long.rs", DECLARATIONS);
    let len = long.content.len() as u64;
    let (corpus, hits) = first_page(
        vec![long.clone()],
        &query,
        options(ResultType::FileMatch, 1, max),
    );
    let position = hits[0].rank.identity.file;
    let stored = reader(&corpus, &position).file(position.file_ordinal);
    assert_eq!(
        stored.symbols().len(),
        DECLARATIONS,
        "every declaration kept"
    );
    assert_eq!(pairs(&hits[0]), [(len - 6, len - 1)]);
    // The rendering, the content-match bytes of the row included: one unit per content byte for
    // the occurrences, one per declaration for the tiers (its sweep; the declarations have ended
    // at the match, so none is open at it), and a bounded rest for the range and the chunks.
    let units = rendered_units(&corpus, &query, "b/long.rs");
    let declarations = DECLARATIONS as u64;
    assert!(
        units < len + 2 * declarations + 2048,
        "{units} units, {len} bytes, {declarations} declarations"
    );
    // After the hit `a/retry.rs`, a stop inside the tier pass of `b/long.rs` leaves it
    // uncommitted: the page holds the first hit and `next` is its rank.
    let corpus = Corpus::served(repository(
        1,
        vec![vec![file("a/retry.rs", "retry retry\n"), long]],
    ));
    let two = options(ResultType::FileMatch, 2, max);
    let full = corpus.search(&query, two, UNBOUNDED, None).unwrap();
    let hits = file_hits(&full);
    assert_eq!(
        hits.iter()
            .map(|h| h.file.path.as_str())
            .collect::<Vec<_>>(),
        ["a/retry.rs", "b/long.rs"]
    );
    let first = hits[0].clone();
    // The tier pass's reservation, one unit for the match and one per declaration, is the last
    // before the chunks (the snippet bytes and 32 for the one kept range) and the row.
    let after = SearchOptions::default().snippet_bytes as u64 + 32 + row_bytes(hits[1]) as u64;
    let end = full.execution.work_units - after;
    for units in [end - declarations, end - declarations / 2, end - 1] {
        let page = corpus.search(&query, two, units, None).unwrap();
        assert!(stopped(&page), "{units} units");
        assert_eq!(file_hits(&page), [&first], "{units} units");
        assert_eq!(next_rank(&page), Some(first.rank.clone()), "{units} units");
    }
    let page = corpus.search(&query, two, end, None).unwrap();
    assert!(stopped(&page), "with the tier pass paid, the chunks stop");
}

/// The pool of the capped renderings: fan-out over every shard.
fn pool() -> corfedo_search::WorkerPool {
    crate::common::fan_out_pool(4, Box::new(|| Some(Box::new(()) as Box<dyn Send>)))
}

/// The page of `query` over `corpus` with `options` without workers and with `pool`, after
/// checking that the pages are equal; and the work units of both.
fn capped_pages(
    corpus: &Corpus,
    query: &PreparedQuery,
    options: SearchOptions,
) -> (Vec<SearchHit>, u64, u64) {
    let alone = corpus.search(query, options, UNBOUNDED, None).unwrap();
    let pool = pool();
    let pooled = corpus
        .search_with(query, options, UNBOUNDED, None, Some(&pool))
        .unwrap();
    assert_eq!(pooled.results, alone.results);
    assert_eq!(pooled.next, alone.next);
    let hits = file_hits(&alone).into_iter().cloned().collect();
    (
        hits,
        alone.execution.work_units,
        pooled.execution.work_units,
    )
}

/// A file of `lines` lines `line` with the declaration `policy` over each `(from, to)`, its first
/// and last line.
fn lines_file(path: &str, line: &str, lines: usize, declarations: &[(usize, usize)]) -> FileInput {
    let content = line.repeat(lines);
    let mut input = file(path, &content);
    let width = line.len();
    for &(from, to) in declarations {
        let (start, end) = (from * width, (to + 1) * width - 1);
        let declaration = symbol(
            &input,
            "policy",
            SymbolType::Function,
            start as u32,
            end as u32,
        );
        input.symbols.push(declaration);
    }
    input
}

/// The page of `query` over a corpus of `file` four times, two per partition, with `options`,
/// compared with the reference: its hits, each hit's ranges those the reference keeps of its
/// ranges and truncated, and each chunk the content of its range. Returns the content match of
/// the first hit, whose ranges are `all`, and the work units of the page without and with
/// workers.
fn capped(
    file: impl Fn(&str) -> FileInput,
    query: &PreparedQuery,
    options: SearchOptions,
) -> (corfedo_search::ContentMatch, Vec<(u64, u64)>, [u64; 2]) {
    let parts = (0..2)
        .map(|p| (0..2).map(|i| file(&format!("src/p{p}{i}.rs"))).collect())
        .collect();
    let corpus = Corpus::served(repository(1, parts));
    let (hits, alone, pooled) = capped_pages(&corpus, query, options);
    assert_eq!(hits.len(), 4);
    let mut first = None;
    for hit in &hits {
        let position = hit.rank.identity.file;
        let reader = reader(&corpus, &position);
        let ordinal = position.file_ordinal;
        let (all, dropped) = rendered(query, reader, ordinal, options.max_file_bytes);
        let content_match = hit.content_match.clone().unwrap();
        let kept = kept_ranges(reader, ordinal, &all, options.max_ranges_per_hit);
        assert_eq!(pairs(hit), kept);
        assert_eq!(
            content_match.ranges_truncated,
            dropped || all.len() > options.max_ranges_per_hit
        );
        let content = reader.file(ordinal).content();
        for chunk in &content_match.chunks {
            let bytes = &content[chunk.range.start() as usize..chunk.range.end() as usize];
            assert_eq!(chunk.content.as_bytes(), bytes);
        }
        first.get_or_insert((content_match, all));
    }
    let (content_match, all) = first.unwrap();
    (content_match, all, [alone, pooled])
}

#[test]
fn a_hit_renders_the_first_ranges_of_its_capture_and_term_occurrences_together() {
    // 70,000 lines `retry a`: the term `retry` at 8k and the one-byte phrase `a` at 8k + 6, more
    // than 65,536 of each. The hit's ranges are the first 65,536 of both together, the two of
    // each line up to line 32,767. The declaration over lines 32,766 to 32,769 holds four of
    // them (tier 1) and four left out; the one over lines 60,000 to 60,002 holds none.
    const LINES: usize = 70_000;
    let file = |path: &str| {
        lines_file(
            path,
            "retry a\n",
            LINES,
            &[(32_766, 32_769), (60_000, 60_002)],
        )
    };
    let query = prepare(and(vec![text("retry"), literal_query("a")]));
    let line = |l: u64| [(8 * l, 8 * l + 5), (8 * l + 6, 8 * l + 7)];
    // The four ranges of tier 1 and the first of tier 2, in file order.
    for (max_ranges, tier_2_lines) in [(256, 126), (6, 1)] {
        let mut options = options(
            ResultType::FileMatch,
            4,
            SearchOptions::default().max_file_bytes,
        );
        options.max_ranges_per_hit = max_ranges;
        let (content_match, all, units) = capped(file, &query, options);
        assert_eq!(all, (0..32_768).flat_map(line).collect::<Vec<_>>());
        let kept: Vec<(u64, u64)> = (0..tier_2_lines)
            .chain(32_766..32_768)
            .flat_map(line)
            .collect();
        let got: Vec<(u64, u64)> = content_match
            .ranges
            .iter()
            .map(|r| (r.start(), r.end()))
            .collect();
        assert_eq!(got, kept, "{max_ranges} ranges");
        assert!(content_match.ranges_truncated && content_match.chunks_truncated);
        let chunks: Vec<(u64, u64)> = content_match
            .chunks
            .iter()
            .map(|c| (c.range.start(), c.range.end()))
            .collect();
        if max_ranges == 6 {
            // The declaration's chunk, then the chunk of the file's first line.
            assert_eq!(chunks.len(), 2, "{chunks:?}");
            assert!(
                chunks[0].0 <= 8 * 32_766 && 8 * 32_768 <= chunks[0].1,
                "{chunks:?}"
            );
            assert_eq!(chunks[1].0, 0, "{chunks:?}");
        } else {
            // The capture and the occurrences stop after their first 65,536 ranges and one more:
            // 5,186,875 units without and with workers. A capture that read the whole file
            // would cost 5,418,967, a term scan that did 6,527,199, both 6,759,291.
            assert!(units.iter().all(|u| *u <= 5_300_000), "{units:?} units");
        }
    }
}

#[test]
fn a_hit_just_over_the_render_cap_leaves_out_its_last_range() {
    // Lines of the one-byte phrase `=` (captured ranges only) and of the term `retry` (term
    // occurrences only), 65,536 and 65,537 of them, the last inside a declaration (tier 1): with
    // 65,536 ranges the hit renders the last one first, with 65,537 it leaves it out.
    for (query, text_line) in [(literal_query("="), "=\n"), (text("retry"), "retry\n")] {
        let query = prepare(query);
        let width = text_line.len() as u64;
        let len = if text_line == "=\n" { 1 } else { 5 };
        for lines in [RENDER_RANGES, RENDER_RANGES + 1] {
            let file = |path: &str| lines_file(path, text_line, lines, &[(lines - 1, lines - 1)]);
            let mut options = options(
                ResultType::FileMatch,
                4,
                SearchOptions::default().max_file_bytes,
            );
            options.max_ranges_per_hit = 4;
            let (content_match, all, _) = capped(file, &query, options);
            let range = |l: u64| (width * l, width * l + len);
            let case = format!("{text_line:?} {lines} lines");
            assert_eq!(all.len(), RENDER_RANGES, "{case}");
            assert_eq!(all.last(), Some(&range(RENDER_RANGES as u64 - 1)), "{case}");
            let got: Vec<(u64, u64)> = content_match
                .ranges
                .iter()
                .map(|r| (r.start(), r.end()))
                .collect();
            let last = (lines - 1) as u64;
            let expected: Vec<(u64, u64)> = if lines == RENDER_RANGES {
                vec![range(0), range(1), range(2), range(last)]
            } else {
                (0..4).map(range).collect()
            };
            assert_eq!(got, expected, "{case}");
            assert!(content_match.ranges_truncated, "{case}");
        }
    }
}

/// The offset of line `k` of a file of the line `first` and then lines `line`.
fn offset(first: &str, line: &str, k: u64) -> u64 {
    if k == 0 {
        0
    } else {
        first.len() as u64 + (k - 1) * line.len() as u64
    }
}

/// A file of the line `first` and `lines` lines `line`, with the declaration `policy` from the
/// start of line `from` to the end of line `to`; the first line is line 0.
fn after_first(
    path: &str,
    first: &str,
    line: &str,
    lines: usize,
    (from, to): (u64, u64),
) -> FileInput {
    let content = format!("{first}{}", line.repeat(lines));
    let mut input = file(path, &content);
    let (start, end) = (offset(first, line, from), offset(first, line, to + 1) - 1);
    let declaration = symbol(
        &input,
        "policy",
        SymbolType::Function,
        start as u32,
        end as u32,
    );
    input.symbols.push(declaration);
    input
}

/// The ranges of `content_match`.
fn match_pairs(content_match: &corfedo_search::ContentMatch) -> Vec<(u64, u64)> {
    content_match
        .ranges
        .iter()
        .map(|r| (r.start(), r.end()))
        .collect()
}

#[test]
fn the_cut_counts_distinct_ranges_before_overlapping_ones_merge() {
    // `retry` and then 40,000 lines `retry-ab`. On line k >= 1 at s the term `retry` is at
    // s..s+5, and the phrases `retry-a` (s..s+7, overlapping the term) and `-ab` (s+5..s+8,
    // overlapping that phrase), which are not identifiers and give no terms, are captured as
    // s..s+8. The distinct ranges in file order are 0..5
    // and then s..s+5 and s..s+8 per line: the 65,536th is s..s+5 of line 32,768, whose s..s+8,
    // with the same start, is left out. A cut after the merge would count one range per line
    // and keep every line. The declaration over lines 32,767 to 32,769 holds the last two kept
    // ranges (tier 1).
    const FIRST: &str = "retry\n";
    const LINE: &str = "retry-ab\n";
    let file = |path: &str| after_first(path, FIRST, LINE, 40_000, (32_767, 32_769));
    let query = prepare(and(vec![
        text("retry"),
        literal_query("retry-a"),
        literal_query("-ab"),
    ]));
    let mut options = options(
        ResultType::FileMatch,
        4,
        SearchOptions::default().max_file_bytes,
    );
    options.max_ranges_per_hit = 6;
    let (content_match, all, _) = capped(file, &query, options);
    let at = |k: u64| offset(FIRST, LINE, k);
    let merged = |k: u64| (at(k), at(k) + 8);
    let mut expected = vec![(0, 5)];
    expected.extend((1..32_768).map(merged));
    expected.push((at(32_768), at(32_768) + 5));
    assert_eq!(all, expected);
    assert_eq!(
        match_pairs(&content_match),
        [
            (0, 5),
            merged(1),
            merged(2),
            merged(3),
            merged(32_767),
            (at(32_768), at(32_768) + 5)
        ]
    );
    assert!(content_match.ranges_truncated);
}

#[test]
fn a_range_captured_and_found_as_a_term_occurrence_counts_once_at_the_cut() {
    // `=` and then 40,000 lines `retry =`. On line k >= 1 at s the phrase `retry` and the term
    // `retry` give the same range s..s+5, and the phrase `=` gives s+6..s+7. Counted once, the
    // distinct ranges are 0..1 and then two per line: the 65,536th is the range of `retry` on
    // line 32,768, both captured and a term occurrence, and its `=` is left out. Counted twice,
    // the cut would fall on line 21,845. The declaration over lines 32,767 to 32,769 holds the
    // last three kept ranges (tier 1).
    const FIRST: &str = "=\n";
    const LINE: &str = "retry =\n";
    let file = |path: &str| after_first(path, FIRST, LINE, 40_000, (32_767, 32_769));
    let query = prepare(and(vec![
        text("retry"),
        literal_query("retry"),
        literal_query("="),
    ]));
    let mut options = options(
        ResultType::FileMatch,
        4,
        SearchOptions::default().max_file_bytes,
    );
    options.max_ranges_per_hit = 6;
    let (content_match, all, _) = capped(file, &query, options);
    let at = |k: u64| offset(FIRST, LINE, k);
    let line = |k: u64| [(at(k), at(k) + 5), (at(k) + 6, at(k) + 7)];
    let mut expected = vec![(0, 1)];
    expected.extend((1..32_768).flat_map(line));
    expected.push(line(32_768)[0]);
    assert_eq!(all.len(), RENDER_RANGES);
    assert_eq!(all, expected);
    let [first, second] = line(1);
    let [third, fourth] = line(32_767);
    assert_eq!(
        match_pairs(&content_match),
        [(0, 1), first, second, third, fourth, line(32_768)[0]]
    );
    assert!(content_match.ranges_truncated);
}

/// An identifier literal whose ranges merge with another content leaf's keeps its term
/// occurrences at the cut: in 40,000 `retry-ab` lines the literals `retry`, `retry-a` and `-ab`
/// capture merged ranges, and the token starts of `retry` count as distinct ranges before the
/// cut as they do without workers and with them.
#[test]
fn an_identifier_literal_merged_with_other_captures_keeps_its_occurrences_at_the_cut() {
    const FIRST: &str = "retry\n";
    const LINE: &str = "retry-ab\n";
    let query = prepare(and(vec![
        literal_query("retry"),
        literal_query("retry-a"),
        literal_query("-ab"),
    ]));
    let mut options = options(
        ResultType::FileMatch,
        4,
        SearchOptions::default().max_file_bytes,
    );
    options.max_ranges_per_hit = 6;
    let parts = (0..2)
        .map(|p| {
            (0..2)
                .map(|i| {
                    after_first(
                        &format!("src/p{p}{i}.rs"),
                        FIRST,
                        LINE,
                        40_000,
                        (32_767, 32_769),
                    )
                })
                .collect()
        })
        .collect();
    let corpus = Corpus::served(repository(1, parts));
    let (hits, _, _) = capped_pages(&corpus, &query, options);
    assert_eq!(hits.len(), 4);
    let at = |k| offset(FIRST, LINE, k);
    let merged = |k| (at(k), at(k) + 8);
    let expected = vec![
        (0, 5),
        merged(1),
        merged(2),
        merged(3),
        merged(32_767),
        (at(32_768), at(32_768) + 5),
    ];
    assert_eq!(pairs(&hits[0]), expected);
}

/// The term occurrences of an identifier literal count toward the cut when a regex's capture
/// spans them: 65,536 `retry` lines under one `retry.*end` match leave ranges out.
#[test]
fn an_identifier_literal_under_a_spanning_capture_leaves_ranges_out() {
    let source = format!("{}end\n", "retry\n".repeat(65_536));
    let query = prepare(and(vec![literal_query("retry"), regex("(?s:retry.*end)")]));
    let (_, hits) = first_page(
        vec![file("a.rs", &source)],
        &query,
        options(
            ResultType::FileMatch,
            1,
            SearchOptions::default().max_file_bytes,
        ),
    );
    assert!(hits[0].content_match.as_ref().unwrap().ranges_truncated);
}

/// The scan of a sparse term stops where the captured ranges of an identifier literal and the
/// term's ranges found so far reach the cut: with `config` after or before 65,537 or 65,536
/// `zip` lines and 1 MiB of spaces, the hits render within the budget that the scan of both
/// terms needed, without reading the spaces.
#[test]
fn the_term_scan_stops_where_captured_and_found_ranges_reach_the_cut() {
    let query = prepare(and(vec![literal_query("zip"), text("config")]));
    let spaces = " ".repeat(1 << 20);
    for (source, budget) in [
        (
            format!("{}{spaces}config\n", "zip\n".repeat(65_537)),
            3_400_000,
        ),
        (
            format!("config\n{}{spaces}", "zip\n".repeat(65_536)),
            6_000_000,
        ),
    ] {
        let corpus = Corpus::served(repository(
            1,
            vec![vec![file("a.rs", &source), file("b.rs", &source)]],
        ));
        let options = options(
            ResultType::FileMatch,
            2,
            SearchOptions::default().max_file_bytes,
        );
        let full = corpus.search(&query, options, UNBOUNDED, None).unwrap();
        assert_eq!(file_hits(&full).len(), 2);
        let bounded = corpus.search(&query, options, budget, None).unwrap();
        assert!(bounded.results == full.results);
        // Two hits of 1.3 MiB: reading the spaces would cost over 2 M units more.
        assert!(
            full.execution.work_units < budget - 1_000_000,
            "{}",
            full.execution.work_units
        );
    }
}

/// A literal whose occurrences another capturing leaf can overlap keeps its term occurrences,
/// which count at the cut: with a second literal, a regex, a literal in a disjunction, and two
/// identifiers whose ends overlap (`parse` and `error` in `parsError`), the capped hits equal
/// the reference without workers and with them.
#[test]
fn literals_overlapped_by_other_captures_render_as_the_reference_at_the_cut() {
    const FIRST: &str = "retry\n";
    const LINE: &str = "retry-ab\n";
    let retries = |path: &str| after_first(path, FIRST, LINE, 40_000, (32_767, 32_769));
    let mut options = options(
        ResultType::FileMatch,
        4,
        SearchOptions::default().max_file_bytes,
    );
    options.max_ranges_per_hit = 6;
    for query in [
        and(vec![literal_query("retry"), literal_query("retry-ab")]),
        and(vec![literal_query("retry"), regex("retry-ab")]),
        and(vec![
            literal_query("retry"),
            or(vec![
                literal_query("never_matches"),
                literal_query("retry-ab"),
            ]),
        ]),
    ] {
        capped(retries, &prepare(query), options);
    }
    let parses = |path: &str| after_first(path, "parse\n", "parsError\n", 25_000, (21_844, 21_846));
    let query = and(vec![literal_query("parse"), literal_query("error")]);
    capped(parses, &prepare(query), options);
}
