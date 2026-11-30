//! Content with `\r\n` line endings and queries with non-ASCII letters against the reference:
//! the engine's evidence, statistics, scores and keys (`engine::compare`), and a search's hits,
//! keys, kept ranges and chunks under the default and a small size limit with every range kept
//! and with one or two. Hand-computed cases pin, for `\r\n` content, the first-line tier of a
//! match that ends before the line's `\r\n`, the `\r` in chunks and regexes whose `$` does not
//! match before a `\r`; and for non-ASCII queries, words without an ASCII part, the ASCII-only
//! folding of phrases and symbol forms, and the Unicode folding of a case-insensitive regex.
use crate::files::{Corpus, UNBOUNDED, file_hits, options};
use crate::support::*;
use corfedo_search::{SearchHit, order};
use corfedo_shard::ShardReader;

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

/// The hits of one unbounded page of `query` over `corpus` holding every hit.
fn page(
    corpus: &Corpus,
    query: &PreparedQuery,
    max_file_bytes: usize,
    max_ranges: usize,
) -> Vec<SearchHit> {
    let mut options = options(ResultType::FileMatch, 100, max_file_bytes);
    options.max_ranges_per_hit = max_ranges;
    let page = corpus.search(query, options, UNBOUNDED, None).unwrap();
    file_hits(&page).into_iter().cloned().collect()
}

/// Compares `query` over `corpus` with the reference: the engine's functions, and per size limit
/// and range count one page of every hit, its keys the reference order's, each hit's ranges
/// those the reference keeps of its ranges, truncated when it has more, and each chunk the
/// content of its range. Returns the hits with ranges.
fn agree(corpus: &Corpus, query: &PreparedQuery, case: &str) -> usize {
    crate::engine::compare(&corpus.fixtures, query, &[], case);
    let mut ranged = 0;
    for limit in [24, SearchOptions::default().max_file_bytes] {
        for max_ranges in [1, 2, 256] {
            let case = format!("{case} limit {limit} ranges {max_ranges}");
            let options = options(ResultType::FileMatch, 100, limit);
            let expected = search(&corpus.request(query, options));
            let hits = page(corpus, query, limit, max_ranges);
            let keys: Vec<Vec<u8>> = hits
                .iter()
                .map(|h| order::ranked(FILE_MATCH, &h.rank))
                .collect();
            let want: Vec<Vec<u8>> = expected.hits().iter().map(|h| h.key.clone()).collect();
            assert_eq!(keys, want, "{case}: keys");
            for hit in &hits {
                let position = hit.rank.identity.file;
                let reader = reader(corpus, &position);
                let ordinal = position.file_ordinal;
                let all = ranges(query, reader, ordinal, limit);
                let path = hit.file.path.as_str();
                let Some(content_match) = &hit.content_match else {
                    assert!(all.is_empty(), "{case}: {path} {all:?}");
                    continue;
                };
                ranged += 1;
                let kept = kept_ranges(reader, ordinal, &all, max_ranges);
                assert_eq!(pairs(hit), kept, "{case}: {path}");
                assert_eq!(
                    content_match.ranges_truncated,
                    all.len() > max_ranges,
                    "{case}: {path}"
                );
                let content = reader.file(ordinal).content();
                for chunk in &content_match.chunks {
                    let bytes = &content[chunk.range.start() as usize..chunk.range.end() as usize];
                    assert_eq!(chunk.content.as_bytes(), bytes, "{case}: {path}");
                }
            }
        }
    }
    ranged
}

/// The file at `path` with `content` and, per `(name, kind, from, to)`, a declaration from the
/// first `from` to the end of the first `to` after it.
pub(crate) fn declared(
    path: &str,
    content: &str,
    declarations: &[(&str, SymbolType, &str, &str)],
) -> FileInput {
    let mut input = file(path, content);
    for (name, kind, from, to) in declarations {
        let start = content.find(from).unwrap();
        let end = content[start..].find(to).unwrap() + start + to.len();
        input
            .symbols
            .push(symbol(&input, name, *kind, start as u32, end as u32));
    }
    input
}

/// `RetryBudget`'s first line `struct RetryBudget\r\n` ends its name `Budget` just before the
/// `\r\n`; `budget` and `retry` also occur inside `check` and inside `RetryBudget`.
const BUDGET_CRLF: &str = "fn check() {\r\n    let x = budget;\r\n}\r\nstruct RetryBudget\r\n{\r\n    retry: u32,\r\n}\r\n";
const POLICY_CRLF: &str = "// retry policy\r\nfn retry_policy() {\r\n    retry();\r\n}\r\n";

/// Repository 50: two `\r\n` files with declarations, the second's `\n` twin, and short files
/// under the small size limit.
fn crlf() -> Vec<Fixture> {
    let policy = |path: &str, content: &str| {
        let declaration = ("retry_policy", SymbolType::Function, "fn retry_policy", "}");
        declared(path, content, &[declaration])
    };
    let budget = declared(
        "src/budget.rs",
        BUDGET_CRLF,
        &[
            ("check", SymbolType::Function, "fn check", "}"),
            ("RetryBudget", SymbolType::Struct, "struct", "u32,\r\n}"),
        ],
    );
    repository(
        50,
        vec![
            vec![
                budget,
                policy("src/policy.rs", POLICY_CRLF),
                policy("src/unix.rs", &POLICY_CRLF.replace("\r\n", "\n")),
            ],
            vec![
                file("src/short.rs", "retry();\r\n}\r\n"),
                file("src/short_unix.rs", "retry();\n}\n"),
                file("src/word.rs", "budget\r\n"),
            ],
        ],
    )
}

#[test]
fn crlf_content_equals_the_reference() {
    let corpus = Corpus::served(crlf());
    let queries = [
        text("retry budget"),
        text("budget"),
        text("retry_policy check"),
        literal_query("retry_policy"),
        literal_query("();\r\n}"),
        literal_query("Budget\r\n{"),
        regex(r"\);$"),
        regex(r"\);\r$"),
        regex(r"^\}\r?$"),
        regex(r"(?s)retry\(\);.\n"),
        and(vec![text("retry"), not(regex(r"\r"))]),
        and(vec![text("budget"), regex(r"get\r")]),
        or(vec![text("check"), literal_query("policy\r\n")]),
    ];
    let mut ranged = 0;
    for (i, ast) in queries.iter().enumerate() {
        ranged += agree(
            &corpus,
            &prepare(ast.clone()),
            &format!("query {i} {ast:?}"),
        );
    }
    assert!(ranged > 60, "{ranged} hits with ranges");
    let paths = |ast: SearchAst| -> Vec<String> {
        let mut paths: Vec<String> = page(&corpus, &prepare(ast), 1 << 20, 256)
            .iter()
            .map(|h| h.file.path.as_str().to_owned())
            .collect();
        paths.sort();
        paths
    };
    // A multi-line `$` matches before `\n` only, so `);$` matches the `\n` files alone.
    assert_eq!(paths(regex(r"\);$")), ["src/short_unix.rs", "src/unix.rs"]);
    assert_eq!(paths(regex(r"\);\r$")), ["src/policy.rs", "src/short.rs"]);
}

#[test]
fn a_match_ending_before_a_crlf_on_a_declarations_first_line_gets_the_first_line_tier() {
    let corpus = Corpus::served(crlf());
    let at = |needle: &str| BUDGET_CRLF.find(needle).unwrap() as u64;
    // `budget` begins at two token starts: inside `check` on its second line (tier 1) and as
    // `Budget` on `RetryBudget`'s first line, ending at its `\r` (tier 0). The engine and the
    // reference end a declaration's first line at its `\n`, so the `\r` belongs to the first
    // line; a match ending before the `\r` is on it either way.
    let inside = (at("budget;"), at("budget;") + 6);
    let first_line = (at("Budget\r"), at("Budget\r") + 6);
    let query = prepare(text("budget"));
    let budget = |hits: Vec<SearchHit>| {
        hits.into_iter()
            .find(|h| h.file.path.as_str() == "src/budget.rs")
            .unwrap()
    };
    let max = SearchOptions::default().max_file_bytes;
    let one = budget(page(&corpus, &query, max, 1));
    assert_eq!(pairs(&one), [first_line]);
    let content_match = one.content_match.unwrap();
    assert!(content_match.ranges_truncated);
    // Two lines of context on each side of line 3; each line keeps its `\r\n`.
    let [chunk] = &content_match.chunks[..] else {
        panic!("one chunk")
    };
    assert_eq!(
        chunk.content,
        "    let x = budget;\r\n}\r\nstruct RetryBudget\r\n{\r\n    retry: u32,\r\n"
    );
    let both = budget(page(&corpus, &query, max, 256));
    assert_eq!(pairs(&both), [inside, first_line]);
    // A range that takes in the `\r` is no longer in the name: `Budget\r` merged from the term
    // and the regex `get\r` is inside the declaration, tier 1, kept after `check`'s tier-1 range
    // in file order.
    let merged = prepare(and(vec![text("budget"), regex(r"get\r")]));
    let hit = budget(page(&corpus, &merged, max, 1));
    assert_eq!(pairs(&hit), [inside]);
    let hit = budget(page(&corpus, &merged, max, 256));
    assert_eq!(pairs(&hit), [inside, (first_line.0, first_line.1 + 1)]);
}

const H_CONTENT: &str = "struct ÄrgerPolicy;\nlet x = ärgerPolicy;\n";

/// Repository 60: non-ASCII letters in identifiers, words and phrases, in both ASCII and
/// non-ASCII case, and ASCII words directly after non-ASCII punctuation, a no-break space, a CJK
/// character and a byte-order mark.
fn non_ascii() -> Vec<Fixture> {
    repository(
        60,
        vec![
            vec![
                file("src/a.rs", "let größe = 1;\nlet GRößE = 2;\n"),
                file("src/b.rs", "let GRÖßE = 3;\n"),
                declared(
                    "src/c.rs",
                    "fn getGröße() {}\nfn getgröße() {}\n",
                    &[("getGröße", SymbolType::Function, "fn getGröße", "{}")],
                ),
                file("src/d.rs", "naïve NAïVE NAÏVE naïveté\n"),
                file("src/e.rs", "検索 retry\n"),
                file("src/f.rs", "検索エンジン\n"),
            ],
            vec![
                file(
                    "src/g.rs",
                    "Maß_Einheit maß_einheit (_Einheit) (_einheit)\n",
                ),
                declared(
                    "src/h.rs",
                    H_CONTENT,
                    &[("ÄrgerPolicy", SymbolType::Struct, "struct", ";")],
                ),
                file("src/i.rs", "ölfilter\n"),
                file("src/j.rs", "ÖLFILTER Ölfilter\n"),
                file("src/k.rs", "größenordnung x_enordnung GRÖSSENORDNUNG\n"),
                file("docs/größenordnung.md", "retry\n"),
                file("src/l.rs", "CaféSize cafe_size MASSEINHEIT einheit\n"),
            ],
            vec![
                file("src/dash.rs", "limit\u{2014}backoff\n"),
                file("src/quote.rs", "\u{201c}jitter\u{201d}\n"),
                file("src/colon.rs", "期限\u{ff1a}deadline\n"),
                file("src/space.rs", "max\u{a0}attempts\n"),
                file("src/cjk.rs", "検索timeout\n"),
                file("src/bom.rs", "\u{feff}package main\n"),
            ],
        ],
    )
}

fn case_literal(text: &str, case_mode: CaseMode) -> SearchAst {
    SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode,
    }
}

#[test]
fn non_ascii_query_forms_equal_the_reference() {
    // A word without a run of three `[A-Za-z0-9_]` bytes gives no term, and a tree of such text
    // nodes alone is invalid.
    for words in ["größe", "naïve", "検索", "検索 größe"] {
        assert!(PreparedQuery::new(text(words)).is_err(), "{words}");
    }
    let corpus = Corpus::served(non_ascii());
    let queries = [
        // Word terms, forms ASCII-lowercased: `enordnung`, `vet`, `einheit`, `caf` and `size`.
        text("größenordnung retry"),
        text("naïveté"),
        text("MaßEinheit"),
        text("CaféSize"),
        text("検索 retry"),
        // Symbol terms with an ASCII uppercase letter, forms as written: `getGr`, `_Einheit`,
        // `rgerPolicy`.
        text("getGröße"),
        text("Maß_Einheit"),
        text("ÄrgerPolicy"),
        text("getGröße retry"),
        literal_query("größe"),
        literal_query("GRößE"),
        literal_query("Ölfilter"),
        literal_query("ölfilter"),
        literal_query("naïve"),
        literal_query("検索"),
        literal_query("getGröße"),
        case_literal("größe", CaseMode::Yes),
        case_literal("GRößE", CaseMode::No),
        case_literal("ölfilter", CaseMode::No),
        regex("größe"),
        regex("GRÖßE"),
        regex("Ölfilter"),
        regex("検索.*retry"),
        regex("na[ïÏ]ve"),
        and(vec![literal_query("größe"), not(literal_query("GRößE"))]),
        or(vec![text("getGröße"), literal_query("Ölfilter")]),
        // Words directly after `—`, `“`, `：`, a no-break space, `索` and a byte-order mark.
        text("backoff"),
        text("jitter"),
        text("deadline"),
        text("attempts"),
        text("timeout"),
        text("package"),
    ];
    let mut ranged = 0;
    for (i, ast) in queries.iter().enumerate() {
        ranged += agree(
            &corpus,
            &prepare(ast.clone()),
            &format!("query {i} {ast:?}"),
        );
    }
    assert!(ranged > 60, "{ranged} hits with ranges");
    let paths = |ast: SearchAst| -> Vec<String> {
        let mut paths: Vec<String> = page(&corpus, &prepare(ast), 1 << 20, 256)
            .iter()
            .map(|h| h.file.path.as_str().to_owned())
            .collect();
        paths.sort();
        paths
    };
    // A phrase folds ASCII letters only: `größe` matches `GRößE`, `getGröße` and `größenordnung`
    // but not `GRÖßE`; `Ölfilter` has no ASCII uppercase letter, so it matches `ÖLFILTER` and `Ölfilter`
    // but not `ölfilter`.
    assert_eq!(
        paths(literal_query("größe")),
        ["src/a.rs", "src/c.rs", "src/k.rs"]
    );
    assert_eq!(paths(literal_query("Ölfilter")), ["src/j.rs"]);
    assert_eq!(paths(literal_query("ölfilter")), ["src/i.rs"]);
    // `GRößE` has ASCII uppercase letters: as written.
    let sensitive = page(&corpus, &prepare(literal_query("GRößE")), 1 << 20, 256);
    let at = "let größe = 1;\nlet ".len() as u64;
    assert_eq!(pairs(&sensitive[0]), [(at, at + "GRößE".len() as u64)]);
    // A case-insensitive regex folds Unicode letters too.
    assert_eq!(
        paths(regex("größe")),
        ["src/a.rs", "src/b.rs", "src/c.rs", "src/k.rs"]
    );
    assert_eq!(paths(regex("Ölfilter")), ["src/i.rs", "src/j.rs"]);
    // The symbol `getGröße` matches its form `getGr` as written: not `getgröße`.
    let symbol = page(&corpus, &prepare(text("getGröße")), 1 << 20, 256);
    assert_eq!(symbol.len(), 1);
    assert_eq!(pairs(&symbol[0]), [(3, 8)]);
    // A non-ASCII byte is no word byte, so `rgerPolicy` begins at a token start after `Ä` and
    // after `ä`: the file that declares `ÄrgerPolicy` is a hit with both ranges.
    let declaration = page(&corpus, &prepare(text("ÄrgerPolicy")), 1 << 20, 256);
    let [hit] = &declaration[..] else {
        panic!("one hit")
    };
    assert_eq!(hit.file.path.as_str(), "src/h.rs");
    let declared = H_CONTENT.find("rgerPolicy").unwrap() as u64;
    let used = H_CONTENT.rfind("rgerPolicy").unwrap() as u64;
    assert_eq!(pairs(hit), [(declared, declared + 10), (used, used + 10)]);
    // `enordnung` begins at a token start after `ß` and after `_`, in content and in the path.
    assert_eq!(
        paths(text("größenordnung")),
        ["docs/größenordnung.md", "src/k.rs"]
    );
    for (word, path) in [
        ("backoff", "src/dash.rs"),
        ("jitter", "src/quote.rs"),
        ("deadline", "src/colon.rs"),
        ("attempts", "src/space.rs"),
        ("timeout", "src/cjk.rs"),
        ("package", "src/bom.rs"),
    ] {
        assert_eq!(paths(text(word)), [path], "{word}");
    }
}
