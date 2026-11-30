mod common;
use common::*;
use corfedo_query::{CaseMode, SearchAst};
use corfedo_search::*;
use corfedo_shard::grams::{UNIT_BYTES, UNIT_OVERLAP};

/// Text without the letters `k`–`z`, so placed text containing them occurs only where placed.
fn filler(len: usize) -> String {
    "abcdefghij\n".repeat(len / 11 + 1)[..len].to_string()
}

fn at(len: usize, placed: &[(usize, &str)]) -> String {
    let mut text = filler(len).into_bytes();
    for (offset, s) in placed {
        text[*offset..offset + s.len()].copy_from_slice(s.as_bytes());
    }
    String::from_utf8(text).unwrap()
}

fn search(engine: &SearchEngine, query: SearchAst, ranges: usize) -> SearchPage {
    let mut request = request(engine, query);
    request.scope = scope(&[1]);
    request.options.max_ranges_per_hit = ranges;
    engine
        .search(None, request, Cancellation::default())
        .unwrap()
}

fn regex(pattern: &str) -> SearchAst {
    SearchAst::Regex {
        pattern: pattern.into(),
        field: None,
        case_mode: CaseMode::Yes,
    }
}

/// The non-overlapping occurrences of `needle` from the start of `text`, as a whole-file scan
/// finds them.
fn greedy(text: &str, needle: &str) -> Vec<(u64, u64)> {
    let (text, needle) = (text.as_bytes(), needle.as_bytes());
    let mut out = vec![];
    let mut i = 0;
    while i + needle.len() <= text.len() {
        if &text[i..i + needle.len()] == needle {
            out.push((i as u64, (i + needle.len()) as u64));
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

fn ranges(page: &SearchPage, path: &str) -> Vec<(u64, u64)> {
    files(page)
        .into_iter()
        .find(|h| h.file.path.as_str() == path)
        .unwrap()
        .content_match
        .as_ref()
        .unwrap()
        .ranges
        .iter()
        .map(|r| (r.start(), r.end()))
        .collect()
}

#[test]
fn literals_are_found_across_unit_edges_and_only_candidate_units_are_read() {
    let engine = SearchEngine::new();
    let len = 6 * UNIT_BYTES + 100;
    // Not an identifier, so the query has no ranking term, whose rendering reads the whole hit.
    let needle = "zq-needle-zq";
    let found = at(
        len,
        &[
            // Across the first unit edge, ending where unit 1's overlap ends, and at the end.
            (UNIT_BYTES - 4, needle),
            (2 * UNIT_BYTES + UNIT_OVERLAP - needle.len(), needle),
            (len - needle.len(), needle),
        ],
    );
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/a.rs", &found),
                // The needle's halves in units far apart: a candidate file without a match.
                file(
                    "src/decoy.rs",
                    &at(len, &[(10, "zq-needl"), (4 * UNIT_BYTES, "needle-zq")]),
                ),
            ],
        )],
        1,
    );
    let page = search(&engine, literal_query(needle), 100);
    assert_eq!(paths(&page), ["src/a.rs".to_string()].into());
    assert_eq!(ranges(&page, "src/a.rs"), greedy(&found, needle));
    // No unit of the decoy holds every quadgram of the needle, so it is not read.
    assert!(
        page.execution.work_units < 3 * len as u64 / 2,
        "{}",
        page.execution.work_units
    );
}

#[test]
fn texts_longer_than_the_overlap_are_found_across_unit_edges() {
    let engine = SearchEngine::new();
    let len = 4 * UNIT_BYTES;
    // 300 pseudo-random letters starting just before unit 1: neither unit holds all of their
    // quadgrams.
    let mut state = 7u32;
    let long: String = (0..300)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            char::from(b'k' + (state >> 16) as u8 % 16)
        })
        .collect();
    let content = at(
        len,
        &[
            (UNIT_BYTES - 5, &long),
            (100, "alpha_marker"),
            (3 * UNIT_BYTES + 10, "omega_marker"),
        ],
    );
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("src/long.rs", &content)],
        )],
        1,
    );
    let page = search(&engine, literal_query(&long), 10);
    assert_eq!(paths(&page), ["src/long.rs".to_string()].into());
    assert_eq!(ranges(&page, "src/long.rs"), greedy(&content, &long));
    // A regex whose literal parts lie in different units.
    let page = search(&engine, regex("alpha_marker[^#]*omega_marker"), 10);
    assert_eq!(paths(&page), ["src/long.rs".to_string()].into());
}

#[test]
fn capture_across_unit_edges_keeps_the_whole_file_occurrences() {
    let engine = SearchEngine::new();
    let len = 5 * UNIT_BYTES + 500;
    // Overlapping candidates of a periodic needle around unit edges, at the overlap's end and in
    // the last unit; a whole-file scan takes them greedily from the left.
    let content = at(
        len,
        &[
            (UNIT_BYTES - 3, "zqzqzqzqz"),
            (2 * UNIT_BYTES - 1, "zqzqz"),
            (2 * UNIT_BYTES + UNIT_OVERLAP - 4, "zqzq"),
            (3 * UNIT_BYTES + UNIT_OVERLAP - 2, "zqzqzq"),
            (len - 5, "zqzqz"),
        ],
    );
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("src/periodic.rs", &content)],
        )],
        1,
    );
    let expected = greedy(&content, "zqzq");
    assert_eq!(expected.len(), 6);
    let page = search(&engine, literal_query("zqzq"), 100);
    assert_eq!(ranges(&page, "src/periodic.rs"), expected);
    assert!(
        !files(&page)[0]
            .content_match
            .as_ref()
            .unwrap()
            .ranges_truncated
    );
    // Kept ranges stop at the cap and are reported truncated.
    let page = search(&engine, literal_query("zqzq"), 3);
    assert_eq!(ranges(&page, "src/periodic.rs"), expected[..3]);
    assert!(
        files(&page)[0]
            .content_match
            .as_ref()
            .unwrap()
            .ranges_truncated
    );
}
