//! How a content regex is verified in a file with several units, observed through the work it
//! is charged: whole-file verification reads the whole file; match-start verification reads
//! the unit holding the regex's parts, whatever the file's lines; line verification reads the
//! lines that intersect that unit.
mod common;
use common::*;
use corfedo_query::{CaseMode, MAX_REGEX_PROGRAM_BYTES, SearchAst};
use corfedo_search::*;
use corfedo_shard::grams::UNIT_BYTES;

#[derive(Debug, PartialEq, Eq)]
enum Rule {
    Whole,
    Bounded,
    Lines,
}

const LEN: usize = 8 * UNIT_BYTES;
/// Bytes beyond the regex's preparation that `pattern` reads in one file of `LEN` bytes,
/// `sample` placed in unit 5 of `filler`.
fn scanned(pattern: &str, case: bool, filler: &str, sample: &str) -> u64 {
    let mut text = filler.repeat(LEN / filler.len() + 1).into_bytes();
    text.truncate(LEN);
    // Spaces around the sample end its words.
    let placed = format!(" {sample} ");
    let at = 5 * UNIT_BYTES + 100;
    text[at..at + placed.len()].copy_from_slice(placed.as_bytes());
    let text = String::from_utf8(text).unwrap();
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(identity(1, 1), 0, 1, vec![file("src/a.rs", &text)])],
        1,
    );
    let mut request = request(
        &engine,
        SearchAst::Regex {
            pattern: pattern.into(),
            field: None,
            case_mode: if case { CaseMode::Yes } else { CaseMode::No },
        },
    );
    request.scope = scope(&[1]);
    let page = engine
        .search(None, request, Cancellation::default())
        .unwrap();
    assert_eq!(files(&page).len(), 1, "{pattern} matches {sample:?}");
    page.execution.work_units - MAX_REGEX_PROGRAM_BYTES as u64
}

/// The rule from a file of short lines and from a file of one line, both without the
/// letters `k`–`z` outside `sample`.
fn rule(pattern: &str, case: bool, sample: &str) -> Rule {
    let small = |filler| scanned(pattern, case, filler, sample) < LEN as u64 / 2;
    match (small("abcdefghij\n"), small("abcdefghij ")) {
        (true, true) => Rule::Bounded,
        (true, false) => Rule::Lines,
        (false, false) => Rule::Whole,
        (false, true) => panic!("{pattern}: a single line read less than short lines"),
    }
}

#[test]
fn content_regexes_are_verified_by_their_length_and_newlines() {
    use Rule::*;
    let x = |n| "x".repeat(n);
    let cases = [
        // No match is longer than 257 bytes.
        (
            r"services\.Add(Singleton|Scoped|Transient)<",
            "services.AddScoped<".to_string(),
            Bounded,
        ),
        (r"\bfn\s{1,4}main\b", "fn  main".into(), Bounded),
        (r"zqfoo.{0,10}", "zqfoo_x".into(), Bounded),
        (r"zqrs[a-z]{253}", format!("zqrs{}", x(253)), Bounded),
        (r"zqrs[a-z]{254}", format!("zqrs{}", x(254)), Lines),
        // A `.` matches up to 4 bytes.
        (r"zqrs.{63}", format!("zqrs{}", x(63)), Bounded),
        (r"zqrs.{64}", format!("zqrs{}", x(64)), Lines),
        (r"zqrs\n\w", "zqrs\nx".into(), Bounded),
        (r"(zqrstuvw\n){25}", "zqrstuvw\n".repeat(25), Bounded),
        // Unbounded, no literal or class with `\n`.
        (r"class \w+Exception\b", "class ZqException".into(), Lines),
        (r"TODO[^\n]*", "TODO later".into(), Lines),
        (r"^import .*;$", "\nimport x;\n".into(), Lines),
        (r"(foo|bar)baz\w+", "foobazx".into(), Lines),
        (r"(zqrstuvwxy){30}", "zqrstuvwxy".repeat(30), Lines),
        // Unbounded, with a class or literal that holds `\n`.
        (
            r"impl\s+\w+\s+for\s+Router",
            "impl X for Router".into(),
            Whole,
        ),
        (r"zqrs[^x]*zqtu", "zqrs zqtu".into(), Whole),
        (r"zqrs(?s:.)*", "zqrs".into(), Whole),
        (r"zqrs\W+", "zqrs ".into(), Whole),
        (r"zqrs\n\w+", "zqrs\nx".into(), Whole),
        (r"(?-u:zqrs[\x00-\x7f]+)", "zqrs ".into(), Whole),
        (r"(zqrstuvwx\n){30}", "zqrstuvwx\n".repeat(30), Whole),
        // No key set of at least 4 bytes.
        (r"[0-9]{40}", "1".repeat(40), Whole),
        (r"[a-z]+_[a-z]+_[a-z]+_[a-z]+", "zq_rs_tu_vw".into(), Whole),
        (r"zqr", "zqr".into(), Whole),
        (r"zq|zqrstu", "zqrstu".into(), Whole),
        (r"(zqrs)?\w+", "zqrs".into(), Whole),
    ];
    for (pattern, sample, expected) in cases {
        assert_eq!(rule(pattern, true, &sample), expected, "{pattern}");
    }
}

#[test]
fn folding_variants_and_alternations_are_parts() {
    // Case `no` folds `s` to `ſ` and `k` to the Kelvin sign: a part holding either is a choice
    // of key sets, and the regex is still verified in units.
    for (pattern, sample) in [
        (r"services\.Add\w+", "services.AddScoped"),
        (r"zqkeystore\w+", "zqkeystorex"),
        (r"(zqalpha|zqomega)_\w+", "zqomega_x"),
    ] {
        assert_eq!(rule(pattern, false, sample), Rule::Lines, "{pattern}");
    }
    // `k` may be the 3-byte Kelvin sign, which lengthens the longest match.
    let sample = format!("zqrs{}", "k".repeat(90));
    assert_eq!(rule(r"(?-u:zqrs)k{90}", true, &sample), Rule::Bounded);
    assert_eq!(rule(r"(?-u:zqrs)k{90}", false, &sample), Rule::Lines);
}
