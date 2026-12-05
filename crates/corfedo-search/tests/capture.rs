#[allow(dead_code)]
#[path = "../src/chunks.rs"]
mod chunks;
mod common;
#[cfg(feature = "allocation-profile")]
#[path = "../src/measurements.rs"]
pub mod measurements;
#[allow(dead_code)]
#[path = "../src/plan/mod.rs"]
mod plan;
#[allow(dead_code, unused_imports)]
#[path = "../src/superindex/mod.rs"]
mod superindex;
use common::*;
use corfedo_model::*;
use corfedo_query::*;
pub use corfedo_search::{PermitSource, SearchError, content};

/// The engine's rendering, for its scan of the ranking terms' occurrences.
#[allow(dead_code)]
#[path = "../src/engine/render.rs"]
mod render;
use corfedo_search::SearchOptions;
const PAGE_CHUNKS: usize = 10;
/// The content match of the rendering, over the chunks of this crate's `chunks`.
struct ContentMatch {
    ranges: Vec<ByteRange>,
    ranges_truncated: bool,
    chunks: Vec<chunks::Chunk>,
    chunks_truncated: bool,
}

#[test]
fn the_term_scan_stops_after_the_render_cap_and_one_more() {
    use render::{FormTable, RENDER_RANGES};
    // 100,000 lines `retry`: the scan adds the first 65,536 occurrences and the next one, which
    // begins the 13th window of 32 KiB. It is charged one unit per byte of the 13 windows it
    // searches and one per occurrence found in them, 496,982 units; the scan of the whole file
    // would cost 700,000.
    let query = PreparedQuery::new(SearchAst::Text {
        text: "retry".into(),
    })
    .unwrap();
    let terms: Vec<_> = query
        .ranking_terms()
        .iter()
        .map(crate::plan::tokens::TermForms::new)
        .collect();
    let table = FormTable::new(&terms, 0);
    let content = "retry\n".repeat(100_000);
    let mut found = vec![];
    let mut work = meter();
    assert_eq!(
        table.occurrences(1, content.as_bytes(), &mut work, &mut found),
        Some(())
    );
    let expected: Vec<ByteRange> = (0..=RENDER_RANGES as u64)
        .map(|k| ByteRange::new(6 * k, 6 * k + 5).unwrap())
        .collect();
    assert_eq!(found, expected);
    let searched: u64 = 13 * 32 * 1024;
    assert_eq!(work.summary().work_units, searched + searched.div_ceil(6));
}

/// The terms of a query whose occurrences the capture of every hit holds: one content form that
/// is the whole text of a content literal of the root conjunction, in a case the literal's
/// matching covers, a literal whose occurrences cannot overlap, and no other content or
/// symbol-name leaf whose ranges could merge with the literal's.
#[test]
fn captured_terms_are_those_of_root_identifier_literals() {
    let content = |text: &str, case_mode| SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode,
    };
    let captured = |ast: SearchAst| {
        let plan = crate::plan::QueryPlan::new(ast).unwrap();
        let forms: Vec<_> = plan
            .query()
            .ranking_terms()
            .iter()
            .map(crate::plan::tokens::TermForms::new)
            .collect();
        (plan.captured_terms(&forms), forms.len())
    };
    let long = "a_very_long_identifier_of_more_than_32_bytes";
    let path = SearchAst::Literal {
        text: "src".into(),
        field: Some(Field::Path),
        case_mode: CaseMode::No,
    };
    for (ast, expected) in [
        (content("parse_header", CaseMode::No), (1, 1)),
        (content("parse_header", CaseMode::Auto), (1, 1)),
        (content("ParseHeader", CaseMode::Auto), (1, 1)),
        (content("ParseHeader", CaseMode::No), (1, 1)),
        (content("ParseHeader", CaseMode::Yes), (1, 1)),
        // Case-sensitive literal, case-insensitive term: the term matches `PARSE_HEADER` too.
        (content("parse_header", CaseMode::Yes), (0, 1)),
        // `status` can overlap itself (`statuStatus`).
        (content("status", CaseMode::No), (0, 1)),
        // The form is cut at 32 bytes.
        (content(long, CaseMode::No), (0, 1)),
        // One term per part of a qualified name.
        (content("Header::parse", CaseMode::No), (0, 2)),
        (
            SearchAst::And(vec![content("parse_header", CaseMode::No), path.clone()]),
            (1, 1),
        ),
        // A second content leaf's ranges can merge with the literal's.
        (
            SearchAst::And(vec![
                content("parse_header", CaseMode::No),
                content("ParseHeader", CaseMode::Auto),
            ]),
            (0, 2),
        ),
        (
            SearchAst::And(vec![
                content("parse_header", CaseMode::No),
                SearchAst::Text {
                    text: "config".into(),
                },
            ]),
            // The ranking terms in canonical order: `config`, then the literal's.
            (0b10, 2),
        ),
        // A literal in a disjunction is not captured for every hit.
        (
            SearchAst::Or(vec![content("parse_header", CaseMode::No), path.clone()]),
            (0, 1),
        ),
        // A text node's term is not a literal's.
        (
            SearchAst::Text {
                text: "parse header".into(),
            },
            (0, 2),
        ),
    ] {
        assert_eq!(captured(ast.clone()), expected, "{ast:?}");
    }
}

fn meter() -> WorkMeter {
    WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap()
}

fn literal(text: &str) -> SearchAst {
    SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode: CaseMode::No,
    }
}

#[test]
fn regex_capture_resumes_with_full_haystack_assertion_context() {
    let text = "xfoo foo xfoo foo éfoo\nfoo";
    let f = fixture(identity(1, 1), 0, 1, vec![file("a.rs", text)]);
    let regex = regex::bytes::Regex::new(r"\bfoo").unwrap();
    let expected: Vec<_> = regex
        .find_iter(text.as_bytes())
        .map(|m| ByteRange::new(m.start() as u64, m.end() as u64).unwrap())
        .collect();
    let plan = plan::QueryPlan::new(SearchAst::Regex {
        pattern: r"\bfoo".into(),
        field: None,
        case_mode: CaseMode::Yes,
    })
    .unwrap();
    let mut context = plan.shard_context(&f.reader);
    let mut evaluator = plan.file_evaluator(&mut context, 0, 1000, true);
    let mut work = meter();
    assert_eq!(evaluator.evaluate(&mut work), Some(true));
    let mut captured = vec![];
    assert_eq!(
        evaluator.capture(usize::MAX, &mut captured, &mut work),
        Some(true)
    );
    assert_eq!(captured, expected);
}

#[test]
fn literal_scan_charges_each_window_and_overlap_once() {
    for sensitive in [true, false] {
        let matcher = plan::literal::LiteralMatcher::new_sensitive("abc", sensitive);
        let bytes = vec![b'x'; 2 * 65536 + 17];
        let mut work = meter();
        assert_eq!(matcher.find_from(&bytes, 0, &mut work), Some(None));
        assert_eq!(work.summary().work_units, bytes.len() as u64 + 4);
        let mut work = meter();
        assert_eq!(matcher.find_from(&bytes, 65536, &mut work), Some(None));
        assert_eq!(work.summary().work_units, (bytes.len() - 65536) as u64 + 2);
        let mut cursor = matcher.occurrences_from(&bytes, 65536);
        assert_eq!(cursor.next(&mut meter()), Some(None));
        assert!(matcher.memory_usage() > 0);
    }
}

#[test]
fn capture_stops_after_its_limit_and_the_start_of_the_next_range() {
    // 1,000 lines `=`: with a limit of 10, the capture adds the first 10 ranges and the next
    // one and reads no further; without a limit it adds all 1,000.
    let text = "=\n".repeat(1000);
    let f = fixture(identity(1, 1), 0, 1, vec![file("a.rs", &text)]);
    let plan = plan::QueryPlan::new(literal("=")).unwrap();
    let all: Vec<ByteRange> = (0..1000)
        .map(|k| ByteRange::new(2 * k, 2 * k + 1).unwrap())
        .collect();
    let mut units = vec![];
    for limit in [10, usize::MAX] {
        let mut context = plan.shard_context(&f.reader);
        let mut evaluator = plan.file_evaluator(&mut context, 0, 1 << 20, true);
        assert_eq!(evaluator.evaluate(&mut meter()), Some(true));
        let mut captured = vec![];
        let mut work = meter();
        assert_eq!(
            evaluator.capture(limit, &mut captured, &mut work),
            Some(true)
        );
        let expected = if limit == 10 { &all[..11] } else { &all[..] };
        assert_eq!(captured, expected, "limit {limit}");
        units.push(work.summary().work_units);
    }
    assert!(units[0] < 100 && units[1] > 2000, "{units:?}");
}

fn filler(len: usize) -> Vec<u8> {
    "abcdefghij\n".repeat(len / 11 + 1).as_bytes()[..len].to_vec()
}

fn put(text: &mut [u8], at: usize, s: &str) {
    text[at..at + s.len()].copy_from_slice(s.as_bytes());
}

/// Whether the file matches and the units its first-match check charges, reading the
/// candidate units of a file with several when `units`.
fn probe(query: SearchAst, text: &[u8], units: bool) -> (Option<bool>, u64) {
    let f = fixture(
        identity(1, 1),
        0,
        1,
        vec![file("a.rs", std::str::from_utf8(text).unwrap())],
    );
    let plan = plan::QueryPlan::new(query).unwrap();
    let mut context = plan.shard_context(&f.reader);
    if units {
        plan.candidates(&mut context, &mut meter()).unwrap();
    }
    let mut evaluator = plan.file_evaluator(&mut context, 0, 1 << 20, false);
    let mut work = meter();
    let matched = evaluator.evaluate(&mut work);
    (matched, work.summary().work_units)
}

fn regex(pattern: &str) -> SearchAst {
    SearchAst::Regex {
        pattern: pattern.into(),
        field: None,
        case_mode: CaseMode::Yes,
    }
}

#[test]
fn the_first_match_check_of_a_whole_file_charges_the_bytes_its_search_may_read() {
    let mut text = filler(10_000);
    // One unit for the leaf node, then the bytes scanned.
    assert_eq!(
        probe(literal("zqfoobar"), &text, false),
        (Some(false), 1 + 10_000)
    );
    put(&mut text, 3000, "zqfoobar");
    // A literal: up to the match end.
    assert_eq!(
        probe(literal("zqfoobar"), &text, false),
        (Some(true), 1 + 3008)
    );
}

/// A file of `len` spaces with `zqfoo` at 3000, `zzz` at `zzz` and newlines at `newlines`.
fn spaced(len: usize, zzz: Option<usize>, newlines: &[usize]) -> Vec<u8> {
    let mut text = vec![b' '; len];
    put(&mut text, 3000, "zqfoo");
    if let Some(at) = zzz {
        put(&mut text, at, "zzz");
    }
    for &at in newlines {
        text[at] = b'\n';
    }
    text
}

/// The first match of `pattern` in `text`.
fn first_match(pattern: &str, text: &[u8]) -> (usize, usize) {
    let m = regex::bytes::Regex::new(pattern)
        .unwrap()
        .find(text)
        .unwrap();
    (m.start(), m.end())
}

#[test]
fn a_regex_first_match_check_is_charged_past_the_match_while_a_longer_match_is_possible() {
    // Bounded: a match is at most 257 bytes long, so the search reads at most 257 bytes past
    // the match end. The preferred alternative is read up to 200 bytes past `zqfoo`.
    let bounded = r"zqfoo(?:[a-z ]{0,200}zzz)?";
    assert_eq!(
        first_match(bounded, &spaced(10_000, Some(3205), &[])),
        (3000, 3208)
    );
    let text = spaced(10_000, Some(3206), &[]);
    assert_eq!(first_match(bounded, &text), (3000, 3005));
    assert_eq!(
        probe(regex(bounded), &text, false),
        (Some(true), 1 + 3005 + 257)
    );
    // Lines: no match contains `\n`, so the search reads to the end of the match's line. The
    // probe is charged to the line end and for the newline search from the match end.
    let lines = r"zqfoo(?:.*zzz)?";
    assert_eq!(
        first_match(lines, &spaced(10_000, Some(3996), &[3999])),
        (3000, 3999)
    );
    let text = spaced(10_000, Some(9500), &[3999]);
    assert_eq!(first_match(lines, &text), (3000, 3005));
    assert_eq!(
        probe(regex(lines), &text, false),
        (Some(true), 1 + 4000 + (4000 - 3005))
    );
    // The probe is charged at most the file: the search cannot read past it. Here the line
    // ends far from the match, and then at the file end, without a newline.
    for newlines in [&[8999][..], &[]] {
        let text = spaced(10_000, None, newlines);
        assert_eq!(
            probe(regex(lines), &text, false),
            (Some(true), 1 + 10_000),
            "{newlines:?}"
        );
    }
    // Whole: a match may span the file, so the probe is charged the whole file.
    let whole = r"(?s)zqfoo(?:.*zzz)?";
    assert_eq!(
        first_match(whole, &spaced(10_000, Some(9997), &[8999])),
        (3000, 10_000)
    );
    let text = spaced(10_000, None, &[8999]);
    assert_eq!(first_match(whole, &text), (3000, 3005));
    assert_eq!(probe(regex(whole), &text, false), (Some(true), 1 + 10_000));
}

#[test]
fn the_first_match_check_in_candidate_units_charges_the_hit_region_its_search_may_read() {
    use corfedo_shard::grams::{UNIT_BYTES as U, UNIT_OVERLAP};
    let len = 4 * U;
    let mut text = filler(len);
    // Unit 1 holds every quadgram of each pattern's literal without a match.
    put(&mut text, U + 1000, "zqfoo foobar zqfoo_123");
    let full = (U + UNIT_OVERLAP) as u64;
    assert_eq!(
        probe(literal("zqfoobar"), &text, true),
        (Some(false), 1 + full)
    );
    // Bounded: a region ends one character (4 bytes) past its unit, and each cursor step
    // charges one unit.
    let bounded = r"zqfoo_[a-z ]{0,200}zzz|zqfoo_[a-z]{3}";
    assert_eq!(
        probe(regex(bounded), &text, true),
        (Some(false), 1 + (1 + full + 4) + 1)
    );
    let at = 2 * U + 1000;
    put(&mut text, at, "zqfoobar zqfoo_bar ");
    // The miss in unit 1 is charged in full, the hit in unit 2 from the unit start: a literal
    // to the match end, a bounded regex 257 bytes past it.
    assert_eq!(
        probe(literal("zqfoobar"), &text, true),
        (Some(true), 1 + full + 1008)
    );
    assert_eq!(
        probe(regex(bounded), &text, true),
        (Some(true), 1 + (1 + full + 4) + (1 + 1018 + 257))
    );
    // Lines: a region spans the lines that intersect its unit, found by newline searches
    // charged with it, and starts where the previous region ended. The hit region is charged
    // to the end of the match's line and for the newline search from the match end.
    let line_end = |at: usize| at + text[at..].iter().position(|&b| b == b'\n').unwrap() + 1;
    let start1 = text[..U].iter().rposition(|&b| b == b'\n').unwrap() + 1;
    let (scan1, scan2) = (2 * U + UNIT_OVERLAP - 1, 3 * U + UNIT_OVERLAP - 1);
    let (end1, end2) = (line_end(scan1), line_end(scan2));
    let miss = 1 + (U - start1 + end1 - scan1) as u64 + (end1 - start1) as u64;
    let (e, line) = (at + 18, line_end(at + 18));
    let hit = 1 + (end2 - scan2) as u64 + (line - end1 + line - e) as u64;
    assert_eq!(
        probe(regex(r"zqfoo_.*zzz|zqfoo_[a-z]+"), &text, true),
        (Some(true), 1 + miss + hit)
    );
}

#[test]
fn bitmap_range_iteration_masks_both_ends() {
    let mut bitmap = superindex::ShardBitmap::new(131);
    for i in [0, 1, 63, 64, 65, 127, 128, 130] {
        bitmap.set(i, true);
    }
    assert_eq!(
        bitmap.iter_range(63..128).collect::<Vec<_>>(),
        [63, 64, 65, 127]
    );
    assert_eq!(
        bitmap.iter_range(65..130).collect::<Vec<_>>(),
        [65, 127, 128]
    );
    assert_eq!(bitmap.iter_range(64..64).count(), 0);
}
