//! Content regexes verified in the candidate units of a file with several units find the
//! whole file's occurrences.
mod common;
use common::*;
use corfedo_query::{CaseMode, MAX_REGEX_PROGRAM_BYTES, SearchAst};
use corfedo_search::*;
use corfedo_shard::grams::{UNIT_BYTES, UNIT_OVERLAP};

/// Text without the letters `k`–`z`, so placed text containing them occurs only where placed.
fn filler(len: usize) -> Vec<u8> {
    "abcdefghij\n".repeat(len / 11 + 1).as_bytes()[..len].to_vec()
}

fn put(text: &mut [u8], at: usize, s: &str) {
    text[at..at + s.len()].copy_from_slice(s.as_bytes());
}

/// Replaces the newlines of `range` with spaces: one long line.
fn long_line(text: &mut [u8], range: std::ops::Range<usize>) {
    for b in &mut text[range] {
        if *b == b'\n' {
            *b = b' ';
        }
    }
}

/// Nine units of placed text around unit edges.
fn content() -> String {
    let u = UNIT_BYTES;
    let len = 8 * u + 500;
    let mut t = filler(len);
    // The end of unit k, its overlap included.
    let end = |k: usize| k * u + u + UNIT_OVERLAP;
    // Across the first unit edge.
    put(&mut t, u - 4, "zqfoo_marker");
    // One line from the middle of unit 1 into unit 4.
    long_line(&mut t, u + u / 2..4 * u + 100);
    put(&mut t, u + u / 2 + 20, "zqfirst");
    // A word run across units 1-2 whose literal tail lies in unit 2.
    let run = format!("zq{}_marker", "w".repeat(u + 300));
    put(&mut t, u + u / 2 + 50, &run);
    put(&mut t, 3 * u + 900, "zqsecond");
    put(&mut t, 2 * u + 5000, "bzq_marker");
    put(&mut t, 3 * u + 2000, "zqalpha_end zqbeta_end");
    // Ending exactly at unit 2's end and followed by a word character.
    put(&mut t, end(2) - 5, "zqendq");
    put(&mut t, end(3) - 6, "zqwordx");
    put(
        &mut t,
        4 * u + 500,
        "class Zq zqException; class Barzq zqException;",
    );
    put(&mut t, 5 * u - 3, "\nzqline_a\n");
    put(&mut t, end(4) - 12, "zqbar_marker");
    put(&mut t, end(5) - 8, "\nzqend\n");
    // CRLF lines, and case-folding variants of `s` and `k` that only case `no` matches.
    put(&mut t, 6 * u + 100, "\r\nzqcrlf_one\r\nzqcrlf_two\r\n");
    put(
        &mut t,
        6 * u + 300,
        "\nzqſtate zqstate z\u{212A}qey zkqey\n",
    );
    put(&mut t, 7 * u - 3, "zqa\nzqb");
    put(&mut t, end(6) - 7, " zqword ");
    // Whitespace across lines and the edge of unit 8.
    put(&mut t, 8 * u - 300, "zqs");
    for b in &mut t[8 * u - 297..8 * u + 300] {
        *b = b'\n';
    }
    put(&mut t, 8 * u + 300, "zqt");
    put(&mut t, len - 12, "zqend_marker");
    String::from_utf8(t).unwrap()
}

const PATTERNS: &[&str] = &[
    r"zq\w+_marker",
    r"zqfirst[^\n]*zqsecond",
    r"zqsecond[^\n]*",
    r"\bzqword\b",
    r"^zqline\w*$",
    r"zqend$",
    r"^zqend",
    r"zqa\s{1,3}zqb",
    r"zqs\s+zqt",
    r"(zqalpha|zqbeta)_end",
    r"class \w+ zqException\b",
    r"[a-z]+_marker",
    r"w{10}_marker",
    r"^zqcrlf\w*\r$",
    r"(?R)^zqcrlf\w*$",
    r"zqstate\b",
    r"z\w?qey",
    r"\Bzq_?marker",
];
fn expected(text: &str, pattern: &str, case: bool) -> Vec<(u64, u64)> {
    let re = regex::bytes::RegexBuilder::new(pattern)
        .multi_line(true)
        .case_insensitive(!case)
        .build()
        .unwrap();
    merged(
        re.find_iter(text.as_bytes())
            .filter(|m| !m.is_empty())
            .map(|m| (m.start() as u64, m.end() as u64))
            .collect(),
    )
}

/// Merges overlapping ranges as capture does.
fn merged(ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = vec![];
    for (s, e) in ranges {
        match out.last_mut() {
            Some(last) if s < last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

fn regex(pattern: &str, case: bool) -> SearchAst {
    SearchAst::Regex {
        pattern: pattern.into(),
        field: None,
        case_mode: if case { CaseMode::Yes } else { CaseMode::No },
    }
}

/// The ranges of `path` and the page's work.
fn found(engine: &SearchEngine, query: SearchAst, path: &str) -> (Vec<(u64, u64)>, u64) {
    let mut request = request(engine, query);
    request.scope = scope(&[1]);
    request.options.max_ranges_per_hit = 100;
    let page = engine
        .search(None, request, Cancellation::default())
        .unwrap();
    let ranges = files(&page)
        .into_iter()
        .find(|h| h.file.path.as_str() == path)
        .and_then(|h| h.content_match.as_ref().map(|m| m.ranges.clone()))
        .unwrap_or_default()
        .iter()
        .map(|r| (r.start(), r.end()))
        .collect();
    (ranges, page.execution.work_units)
}

fn installed(files: Vec<corfedo_shard::FileInput>) -> SearchEngine {
    let engine = SearchEngine::new();
    install(&engine, &[fixture(identity(1, 1), 0, 1, files)], 1);
    engine
}

#[test]
fn regexes_verified_in_units_find_the_whole_file_occurrences() {
    let text = content();
    let engine = installed(vec![
        file("src/a.rs", &text),
        file("src/b.rs", "nothing here"),
    ]);
    for case in [true, false] {
        for pattern in PATTERNS {
            let want = expected(&text, pattern, case);
            assert!(!want.is_empty(), "{pattern} has no match");
            let (ranges, _) = found(&engine, regex(pattern, case), "src/a.rs");
            assert_eq!(ranges, want, "{pattern} case {case}");
        }
    }
    // Only case `no` matches the folding variants.
    assert_eq!(expected(&text, r"zqstate\b", true).len(), 1);
    assert_eq!(expected(&text, r"zqstate\b", false).len(), 2);
}

#[test]
fn candidate_files_are_scanned_only_around_their_candidate_units() {
    let len = 6 * UNIT_BYTES + 100;
    let mut text = filler(len);
    put(&mut text, 4 * UNIT_BYTES + 10, "zqneedle_x(zqother)");
    // The parts of the bounded pattern in different units: a candidate file without a match.
    let mut decoy = filler(len);
    put(&mut decoy, 10, "zqneedle_x");
    put(&mut decoy, 4 * UNIT_BYTES, "(zqother)");
    let engine = installed(vec![
        file("src/a.rs", std::str::from_utf8(&text).unwrap()),
        file("src/decoy.rs", std::str::from_utf8(&decoy).unwrap()),
    ]);
    let at = 4 * UNIT_BYTES as u64 + 10;
    // Bounded, then single line. Beyond the regex's preparation, whole-file verification reads
    // the match's file twice and the decoy once.
    for pattern in [r"zqneedle_\w\(zqother\)", r"zqneedle_\w+\(zqother\)"] {
        let (ranges, work) = found(&engine, regex(pattern, true), "src/a.rs");
        assert_eq!(ranges, [(at, at + 19)], "{pattern}");
        let scanned = work - MAX_REGEX_PROGRAM_BYTES as u64;
        assert!(scanned < len as u64, "{pattern}: {scanned}");
    }
}

/// The ranges of `path` and whether they are truncated, or `None` when the file is not a hit.
fn hit(
    engine: &SearchEngine,
    query: SearchAst,
    path: &str,
    cap: usize,
) -> Option<(Vec<(u64, u64)>, bool)> {
    let mut request = request(engine, query);
    request.scope = scope(&[1]);
    request.options.max_ranges_per_hit = cap;
    let page = engine
        .search(None, request, Cancellation::default())
        .unwrap();
    assert!(page.execution.complete());
    let hit = files(&page)
        .into_iter()
        .find(|h| h.file.path.as_str() == path)?;
    let content = hit.content_match.as_ref().unwrap();
    Some((
        content
            .ranges
            .iter()
            .map(|r| (r.start(), r.end()))
            .collect(),
        content.ranges_truncated,
    ))
}

/// Every match of `pattern`, unmerged.
fn matches(text: &str, pattern: &str, case: bool) -> Vec<(u64, u64)> {
    regex::bytes::RegexBuilder::new(pattern)
        .multi_line(true)
        .case_insensitive(!case)
        .build()
        .unwrap()
        .find_iter(text.as_bytes())
        .filter(|m| !m.is_empty())
        .map(|m| (m.start() as u64, m.end() as u64))
        .collect()
}

/// The ranges capture keeps from several leaves' occurrences, at most `cap`, and whether more
/// were dropped.
fn kept(mut occurrences: Vec<(u64, u64)>, cap: usize) -> (Vec<(u64, u64)>, bool) {
    occurrences.sort_unstable();
    let mut all = merged(occurrences);
    let truncated = all.len() > cap;
    all.truncate(cap);
    (all, truncated)
}

fn literal(text: &str) -> SearchAst {
    SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode: CaseMode::Yes,
    }
}

#[test]
fn look_ahead_and_match_starts_at_unit_ends() {
    let u = UNIT_BYTES;
    let len = 4 * u + 500;
    let mut text = filler(len);
    // A 257-byte match from the unit's last byte, followed by a 4-byte word character.
    put(
        &mut text,
        u - 1,
        &format!("zqalpha{}\u{1D400}", "w".repeat(250)),
    );
    // Starting in unit 1's overlap: unit 1 must not end the match where its bytes end.
    put(&mut text, 2 * u + UNIT_OVERLAP - 7, "zqomega zqbeta");
    // A line ending at unit 2's overlap end: `\z` and `(?-m:$)` see its `\n`.
    put(&mut text, 3 * u + UNIT_OVERLAP - 7, "zqgamma\n");
    let text = String::from_utf8(text).unwrap();
    let engine = installed(vec![file("src/a.rs", &text)]);
    for pattern in [
        r"zqalpha[a-z]{250}\b",
        r"zqalpha[a-z]{250}\B",
        r"zqomega(?: zqbeta)?",
        r"zqgamma\w*\z",
        r"zqgamma\w*(?-m:$)",
        r"zqgamma\w*$",
    ] {
        let want = expected(&text, pattern, true);
        let got = hit(&engine, regex(pattern, true), "src/a.rs", 100).map(|h| h.0);
        assert_eq!(got.unwrap_or_default(), want, "{pattern}");
    }
    assert_eq!(expected(&text, r"zqalpha[a-z]{250}\b", true), []);
    assert_eq!(
        expected(&text, r"zqomega(?: zqbeta)?", true),
        [(2 * u as u64 + 249, 2 * u as u64 + 263)]
    );
    assert_eq!(expected(&text, r"zqgamma\w*\z", true), []);
}

#[test]
fn expressions_and_kept_ranges_on_files_with_several_units() {
    let text = content();
    // A second multi-unit file with the same text: its further units follow the first file's.
    let engine = installed(vec![
        file("src/a.rs", &text),
        file("src/c.rs", &text),
        file("src/b.rs", "zqnothere_x zqsecond"),
    ]);
    let lines = r"zq\w+_marker";
    let bounded = r"(zqalpha|zqbeta)_end";
    let cases: Vec<(SearchAst, Vec<(u64, u64)>)> = vec![
        (
            SearchAst::And(vec![regex(lines, true), literal("zqsecond")]),
            [
                matches(&text, lines, true),
                matches(&text, "zqsecond", true),
            ]
            .concat(),
        ),
        (
            SearchAst::Or(vec![regex(lines, true), regex(bounded, true)]),
            [matches(&text, lines, true), matches(&text, bounded, true)].concat(),
        ),
        (
            SearchAst::And(vec![
                regex(bounded, true),
                SearchAst::Not(Box::new(regex(r"zqnothere_\w", true))),
            ]),
            matches(&text, bounded, true),
        ),
        (
            regex(r"[a-z]+_marker", false),
            matches(&text, r"[a-z]+_marker", false),
        ),
    ];
    for (query, occurrences) in cases {
        for cap in [1, 2, 100] {
            let want = kept(occurrences.clone(), cap);
            for path in ["src/a.rs", "src/c.rs"] {
                let got = hit(&engine, query.clone(), path, cap);
                assert_eq!(got.as_ref(), Some(&want), "{query:?} cap {cap} {path}");
            }
        }
    }
}

#[test]
fn a_regex_without_candidate_units_is_not_scanned_in_a_file_another_leaf_selects() {
    let len = 8 * UNIT_BYTES;
    let mut text = filler(len);
    put(&mut text, 3 * UNIT_BYTES + 33, "zqbeta");
    let engine = installed(vec![file("src/a.rs", std::str::from_utf8(&text).unwrap())]);
    let query = SearchAst::Or(vec![regex(r"zqomega_\w+", true), literal("zqbeta")]);
    let mut request = request(&engine, query);
    request.scope = scope(&[1]);
    let page = engine
        .search(None, request, Cancellation::default())
        .unwrap();
    assert_eq!(files(&page).len(), 1);
    let scanned = page.execution.work_units - MAX_REGEX_PROGRAM_BYTES as u64;
    assert!(scanned < len as u64 / 2, "{scanned}");
}

#[test]
fn files_at_the_one_unit_boundary_find_matches_in_their_last_bytes() {
    for len in [UNIT_BYTES + UNIT_OVERLAP, UNIT_BYTES + UNIT_OVERLAP + 1] {
        let mut text = filler(len);
        put(&mut text, len - 200, "zqfoo_marker");
        put(&mut text, len - 9, "zqend_x\n");
        let text = String::from_utf8(text).unwrap();
        let engine = installed(vec![file("src/a.rs", &text)]);
        for pattern in [r"zq\w+_marker", r"zqend_\w$", r"zqend_\w+\b"] {
            let want = expected(&text, pattern, true);
            assert_eq!(want.len(), 1, "{pattern}");
            let got = hit(&engine, regex(pattern, true), "src/a.rs", 100).unwrap();
            assert_eq!(got.0, want, "{pattern} length {len}");
        }
    }
}

#[test]
fn a_single_line_is_charged_a_bounded_multiple_of_its_length() {
    let len = 8 * UNIT_BYTES;
    // One line, the part only in the last unit.
    let mut text = "abcdefghij ".repeat(len / 11 + 1).into_bytes();
    text.truncate(len);
    put(&mut text, len - 40, "zqgamma_x");
    let text = String::from_utf8(text).unwrap();
    let engine = installed(vec![file("src/a.rs", &text)]);
    let (ranges, work) = found(&engine, regex(r"zqgamma_\w+", true), "src/a.rs");
    assert_eq!(ranges, expected(&text, r"zqgamma_\w+", true));
    let scanned = work - MAX_REGEX_PROGRAM_BYTES as u64;
    assert!(scanned < 3 * len as u64, "{scanned}");
}

struct Seed(u64);
impl Seed {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

#[test]
fn seeded_regexes_find_the_whole_file_occurrences() {
    const TOKENS: &[&str] = &["zqalpha", "zqbeta", "zqkeys", "zq_x1"];
    const PLACED: &[&str] = &[
        "zqalpha",
        "zqbeta",
        "ZQALPHA",
        "zqkeys",
        "zqkeyſ",
        "zq\u{212A}eys",
        "zq_x1",
        "zqalph",
    ];
    const SEPARATORS: &[&str] = &["", " ", "\n", "\r\n", "_", "(", "é", "😀", "\t", "9", "."];
    const BEFORE: &[&str] = &[
        "", r"\b", r"\B", "^", r"\A", r"(?R)^", r".*", r"\w*", r"[^a-z]", r"é?",
    ];
    const BETWEEN: &[&str] = &[
        r".*", r".*?", r"\s{1,3}", r"\w+", r"[^\n]*", r".{0,50}", r"_?", r"\n", r"\W?", " ?",
    ];
    const AFTER: &[&str] = &[
        "",
        r"\b",
        r"\B",
        "$",
        r"\z",
        r"(?-m:$)",
        r"(?R)$",
        r".*",
        r"\w*",
        r".{0,80}",
        r"(?s:.)\b",
        r"\b{end-half}",
        r"(?U).*$",
    ];
    let mut seed = Seed(184);
    let mut checked = 0;
    for _ in 0..8 {
        let len = (1 + seed.below(9)) * UNIT_BYTES + seed.below(UNIT_BYTES);
        let line = [11, 300, 5000, len + 1][seed.below(4)];
        let mut text: Vec<u8> = (0..len)
            .map(|i| {
                if i % line == line - 1 {
                    b'\n'
                } else {
                    b"abc d_9(."[i % 9]
                }
            })
            .collect();
        for _ in 0..150 {
            let s = format!(
                "{}{}{}{}{}",
                seed.pick(SEPARATORS),
                seed.pick(PLACED),
                [" ", "\n", "", "ww"][seed.below(4)]
                    .repeat([1, 2, 3, seed.below(300)][seed.below(4)]),
                seed.pick(PLACED),
                seed.pick(SEPARATORS)
            );
            if s.len() >= len {
                continue;
            }
            let edge = seed.below(len / UNIT_BYTES + 1) * UNIT_BYTES;
            let at = match seed.below(3) {
                0 => (edge + 300).saturating_sub(seed.below(600)),
                1 => (edge + UNIT_OVERLAP + 6).saturating_sub(seed.below(12) + s.len()),
                _ => seed.below(len),
            };
            let at = at.min(len - s.len());
            text[at..at + s.len()].copy_from_slice(s.as_bytes());
        }
        // Placed text may split a multi-byte character: replace the broken bytes.
        while let Err(e) = std::str::from_utf8(&text) {
            text[e.valid_up_to()] = b' ';
        }
        let text = String::from_utf8(text).unwrap();
        let engine = installed(vec![file("src/a.rs", &text)]);
        for _ in 0..30 {
            let pattern = format!(
                "{}{}{}{}{}",
                seed.pick(BEFORE),
                regex_syntax::escape(seed.pick(TOKENS)),
                seed.pick(BETWEEN),
                regex_syntax::escape(seed.pick(TOKENS)),
                seed.pick(AFTER)
            );
            for case in [true, false] {
                let want = kept(matches(&text, &pattern, case), 256);
                let got = hit(&engine, regex(&pattern, case), "src/a.rs", 256).unwrap_or_default();
                assert_eq!(got, want, "{pattern} case {case} length {len} line {line}");
                checked += !want.0.is_empty() as usize;
            }
        }
    }
    assert!(checked > 100, "{checked} queries with matches");
}
