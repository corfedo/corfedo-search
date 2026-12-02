//! Token-postings lookups against a direct token-start scan of the fixture files: per-file
//! evidence, text-node sets and the statistics `N` and `df` of a build, and their work units.
mod common;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::{ExecutionBudget, PartialReason, WorkCancellation, WorkMeter};
use corfedo_query::analysis::{Term, TermKind, TermRole};
use corfedo_query::token_start;
use corfedo_search::plan::tokens::{
    Statistics, TermForms, TokenEvidence, file_evidence, statistics, text_node_files,
};
use corfedo_shard::{FileClass, FileInput, PostingList, ShardReader, TokenField};

const LONG: &str = "averyveryverylongidentifiernamethatexceedsthelimit";

fn meter(limit: u64) -> WorkMeter {
    WorkMeter::new(budget(limit), WorkCancellation::default()).unwrap()
}

fn unlimited() -> WorkMeter {
    WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap()
}

fn tokens(count: u32, declared: bool, path: bool, file: bool) -> TokenEvidence {
    TokenEvidence {
        count,
        declared,
        path,
        file,
    }
}

fn term(text: &str, kind: TermKind, variants: &[&str]) -> Term {
    Term {
        text: text.into(),
        kind,
        role: TermRole::Topic,
        variants: variants.iter().map(|v| (*v).into()).collect(),
    }
}

/// The terms the tests look up: a symbol with an uppercase letter, a lowercase symbol, a word
/// with a variant, a word longer than a key, a qualified symbol, a word in paths only and a
/// word that occurs nowhere.
fn terms() -> Vec<Term> {
    vec![
        term("HttpClient", TermKind::Symbol, &[]),
        term("http_client", TermKind::Symbol, &[]),
        term("retries", TermKind::Word, &["retry"]),
        term(LONG, TermKind::Word, &[]),
        term("Foo::BarBaz", TermKind::Symbol, &[]),
        term("policy", TermKind::Word, &[]),
        term("zzzabsent", TermKind::Word, &[]),
    ]
}

fn declaring(path: &str, content: &str, names: &[(&str, SymbolType)]) -> FileInput {
    let mut f = file(path, content);
    f.symbols = names
        .iter()
        .map(|(name, kind)| symbol(&f, name, *kind, 0, f.content.len() as u32))
        .collect();
    f
}

/// A build of repository 1 in two shards.
fn build() -> Vec<Fixture> {
    let mut stored = file("docs/HttpClientRetries.md", "HttpClient retries\n");
    stored.class = FileClass::Stored;
    let long = format!("{LONG} {LONG}x AVERYVERYVERYLONGIDENTIFIERNAMETHATEXCEEDS\n");
    vec![
        fixture(
            identity(1, 1),
            0,
            2,
            vec![
                declaring(
                    "src/HttpClient.rs",
                    "struct HttpClient;\nlet httpClient = HTTPClient::new();\nhttp_client(); \
                     xHttpClient \u{e9}HttpClient HttpClientFactory\n",
                    &[
                        ("HttpClient", SymbolType::Struct),
                        ("HttpClientFactory", SymbolType::Class),
                        ("new", SymbolType::Function),
                    ],
                ),
                file(
                    "lib/retry_policy.go",
                    "retries retry Retry RETRY retrying unretried retry_count\n",
                ),
                file("lib/long.txt", &long),
                stored,
            ],
        ),
        fixture(
            identity(1, 1),
            1,
            2,
            vec![
                declaring(
                    "tests/http_client_test.rs",
                    "use snake_case; SnakeCase HTTP_CLIENT\n",
                    &[("http_client_works", SymbolType::Function)],
                ),
                declaring(
                    "pkg/Foo.BarBaz.ts",
                    "Foo.BarBaz fooBar FOOBAR barbaz\n",
                    &[
                        ("BarBazLoader", SymbolType::Class),
                        ("foo", SymbolType::Variable),
                    ],
                ),
                declaring(
                    "src/other.rs",
                    "nothing here\n",
                    &[("PolicyStore", SymbolType::Class)],
                ),
            ],
        ),
    ]
}

/// Whether `form` begins at token start `i` of `text`, as written or ASCII case-insensitively.
fn begins(text: &[u8], i: usize, form: &[u8], written: bool) -> bool {
    text.len() - i >= form.len()
        && if written {
            &text[i..i + form.len()] == form
        } else {
            text[i..i + form.len()].eq_ignore_ascii_case(form)
        }
        && token_start(text, i)
}

fn holds(text: &[u8], forms: &[String], written: bool) -> bool {
    (0..text.len()).any(|i| forms.iter().any(|f| begins(text, i, f.as_bytes(), written)))
}
/// A term's evidence in a file by a direct scan of its content, declared names, path and file
/// name.
fn scan(reader: &ShardReader, ordinal: u32, term: &Term) -> TokenEvidence {
    let case = term.kind == TermKind::Symbol && term.text.bytes().any(|b| b.is_ascii_uppercase());
    let (content_forms, path_forms) = (term.content_forms(), term.path_forms());
    let f = reader.file(ordinal);
    let content = f.searchable_content();
    let count = (0..content.len())
        .filter(|i| {
            content_forms
                .iter()
                .any(|form| begins(content, *i, form.as_bytes(), case))
        })
        .count() as u32;
    let declared = f.symbols().any(|o| {
        let s = reader.symbol(o);
        s.declares_name() && holds(s.name_bytes(), &content_forms, case)
    });
    let path = f.path();
    TokenEvidence {
        count,
        declared,
        path: holds(path.as_bytes(), &path_forms, false),
        file: holds(corfedo_scoring::path_stem(path), &path_forms, false),
    }
}

#[test]
fn forms_follow_the_case_rule() {
    let terms = terms();
    let case: Vec<bool> = terms
        .iter()
        .map(|t| TermForms::new(t).case_sensitive())
        .collect();
    assert_eq!(case, [true, false, false, false, true, false, false]);
    let http = TermForms::new(&terms[0]);
    assert_eq!(http.content(), ["HttpClient"]);
    assert_eq!(http.path(), ["httpclient"]);
    let retries = TermForms::new(&terms[2]);
    assert_eq!(retries.content(), ["retries", "retry"]);
    let long = TermForms::new(&terms[3]);
    assert_eq!(long.content(), [&LONG[..32]]);
    assert_eq!(TermForms::new(&terms[4]).content(), ["Foo", "BarBaz"]);
}

#[test]
fn evidence_equals_a_direct_scan() {
    let build = build();
    // Several blocks, so scans start before their range and cross blocks.
    assert!(build[0].reader.token_postings().key_count() > 2 * 16);
    for t in terms() {
        let forms = TermForms::new(&t);
        for shard in &build {
            let reader = &shard.reader;
            let want: Vec<(u32, TokenEvidence)> = (0..reader.file_count())
                .map(|o| (o, scan(reader, o, &t)))
                .filter(|(_, e)| e.any())
                .collect();
            let got = file_evidence(reader.token_postings(), &forms, &mut unlimited()).unwrap();
            assert_eq!(got, want, "{}", t.text);
        }
    }
}

#[test]
fn evidence_covers_each_signal() {
    let build = build();
    let terms = terms();
    // The evidence of term `t` in shard `shard`, by path.
    let evidence = |shard: usize, t: usize| -> Vec<(String, TokenEvidence)> {
        let reader = &build[shard].reader;
        file_evidence(
            reader.token_postings(),
            &TermForms::new(&terms[t]),
            &mut unlimited(),
        )
        .unwrap()
        .into_iter()
        .map(|(o, e)| (reader.file(o).path().to_owned(), e))
        .collect()
    };
    let all = |count| tokens(count, true, true, true);
    // `HttpClient` as written: `struct HttpClient`, the start after `x`, the start after `é` and
    // `HttpClientFactory`; not `httpClient`, `HTTPClient` or in the stored file's content.
    assert_eq!(
        evidence(0, 0),
        [
            (
                "docs/HttpClientRetries.md".into(),
                tokens(0, false, true, true)
            ),
            ("src/HttpClient.rs".into(), all(4)),
        ]
    );
    // Variants: `retries`, `retry`, `Retry`, `RETRY`, `retrying` and `retry_count`; not inside
    // `unretried`.
    assert_eq!(
        evidence(0, 2),
        [
            (
                "docs/HttpClientRetries.md".into(),
                tokens(0, false, true, true)
            ),
            ("lib/retry_policy.go".into(), tokens(6, false, true, true)),
        ]
    );
    // A form cut at 32 bytes matches every key with those 32 bytes, in any case.
    assert_eq!(
        evidence(0, 3),
        [("lib/long.txt".into(), tokens(3, false, false, false))]
    );
    // A lowercase symbol matches ASCII case-insensitively; a qualified symbol matches its parts
    // as written in content and declared names.
    assert_eq!(
        evidence(1, 1),
        [("tests/http_client_test.rs".into(), all(1))]
    );
    assert_eq!(evidence(1, 4), [("pkg/Foo.BarBaz.ts".into(), all(2))]);
    // Declared evidence alone.
    assert_eq!(
        evidence(1, 5),
        [("src/other.rs".into(), tokens(0, true, false, false))]
    );
    assert!(evidence(0, 6).is_empty() && evidence(1, 6).is_empty());
}

#[test]
fn text_node_sets_equal_a_direct_scan() {
    let build = build();
    let terms = terms();
    let nodes: [&[usize]; 5] = [&[0], &[1, 2], &[3, 4, 5], &[6], &[0, 1, 2, 3, 4, 5, 6]];
    for node in nodes {
        let forms: Vec<TermForms> = node.iter().map(|t| TermForms::new(&terms[*t])).collect();
        for shard in &build {
            let reader = &shard.reader;
            let want: Vec<u32> = (0..reader.file_count())
                .filter(|o| node.iter().any(|t| scan(reader, *o, &terms[*t]).any()))
                .collect();
            let got = text_node_files(reader.token_postings(), &forms, &mut unlimited()).unwrap();
            assert_eq!(got, want, "{node:?}");
        }
    }
}

#[test]
fn statistics_equal_a_direct_scan() {
    let build = build();
    let terms = terms();
    let forms: Vec<TermForms> = terms.iter().map(TermForms::new).collect();
    let want = Statistics {
        files: build.iter().map(|s| u64::from(s.reader.file_count())).sum(),
        df: terms
            .iter()
            .map(|t| {
                build
                    .iter()
                    .map(|s| {
                        (0..s.reader.file_count())
                            .filter(|o| {
                                let e = scan(&s.reader, *o, t);
                                e.count > 0 || e.path
                            })
                            .count() as u64
                    })
                    .sum()
            })
            .collect(),
    };
    let got = statistics(
        build.iter().map(|s| s.reader.token_postings()),
        &forms,
        &mut unlimited(),
    )
    .unwrap();
    assert_eq!(got, want);
    assert_eq!(got.files, 7);
    // Declared evidence alone does not count: `src/other.rs` declares `PolicyStore`.
    assert_eq!(got.df[5], 1);
}

/// One shard of ten files `src/a.go` to `src/j.go`, each holding `gamma`, the first also
/// `gammaRay`. Its 15 keys, one block, in order: `a` to `g`, `gamma`, `gammaRay`, `go`, `h`, `i`,
/// `j`, `Ray`, `src`. The content list of `gamma` holds all ten files and is a bitmap of one
/// word; that of `gammaRay` holds one file.
fn charged_shard() -> Fixture {
    let files = (b'a'..=b'j')
        .map(|c| {
            let name = c as char;
            let content = if c == b'a' {
                "gamma gammaRay\n"
            } else {
                "gamma\n"
            };
            file(&format!("src/{name}.go"), content)
        })
        .collect();
    fixture(identity(2, 2), 0, 1, files)
}

#[test]
fn lookups_charge_keys_and_postings_and_stop_with_the_meter() {
    let shard = charged_shard();
    let postings = shard.reader.token_postings();
    let keys: Vec<String> = postings
        .entries()
        .map(|e| String::from_utf8(e.key.as_bytes().to_vec()).unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "a", "b", "c", "d", "e", "f", "g", "gamma", "gammaRay", "go", "h", "i", "j", "Ray",
            "src"
        ]
    );
    let gamma = postings
        .lookup(TokenField::Content, b"gamma", false)
        .next()
        .unwrap();
    assert!(matches!(gamma.list.files, PostingList::Bitmap { words, .. } if words.len() == 8));
    // A lookup of `gamma`: the block search reads the first key of the one block; the scan
    // reads `a` to `g` below the range, `gamma` and `gammaRay` in it and `go`, which ends it;
    // the lists read are the bitmap of `gamma` (one word) and the one posting of `gammaRay`.
    // Paths hold no key of the range, so path evidence and `df` read nothing more. The
    // statistics add the 8 bytes of their one-word bitmap over the shard's files and that word.
    let lookup_units = 1 + 7 + 2 + 1 + 1 + 1;
    let looked = TermForms::new(&term("gamma", TermKind::Word, &[]));
    let forms = std::slice::from_ref(&looked);
    type Lookup<'a> = Box<dyn Fn(&mut WorkMeter) -> bool + 'a>;
    let lookups: [(Lookup, u64); 3] = [
        (
            Box::new(|m| file_evidence(postings, &looked, m).is_some()),
            lookup_units,
        ),
        (
            Box::new(|m| text_node_files(postings, forms, m).is_some()),
            lookup_units,
        ),
        (
            Box::new(|m| statistics([postings], forms, m).is_some()),
            lookup_units + 8 + 1,
        ),
    ];
    for (lookup, units) in &lookups {
        let units = *units;
        let mut work = unlimited();
        assert!(lookup(&mut work));
        assert_eq!(work.summary().work_units, units);
        let mut work = meter(units - 1);
        assert!(!lookup(&mut work));
        assert!(
            work.summary()
                .partial_reasons
                .contains(&PartialReason::WorkLimit)
        );
    }
    // A form found nowhere still charges the keys its scan read: the block's first key, then
    // `a` to `g`, `gamma`, `gammaRay` and `go`, which ends the range of `gamx`.
    let mut work = unlimited();
    let absent = TermForms::new(&term("gamx", TermKind::Word, &[]));
    assert!(
        file_evidence(postings, &absent, &mut work)
            .unwrap()
            .is_empty()
    );
    assert_eq!(work.summary().work_units, 1 + 10);
}

#[test]
fn lookups_that_read_nothing_still_stop() {
    // Neither the path nor the content has an ASCII identifier byte, so the dictionary is empty.
    let shard = fixture(identity(3, 3), 0, 1, vec![file("\u{fc}", "\u{f6}\n")]);
    let postings = shard.reader.token_postings();
    assert_eq!(postings.key_count(), 0);
    let looked = TermForms::new(&term("gamma", TermKind::Word, &[]));
    let forms = std::slice::from_ref(&looked);
    let mut work = unlimited();
    assert_eq!(file_evidence(postings, &looked, &mut work), Some(vec![]));
    assert_eq!(text_node_files(postings, forms, &mut work), Some(vec![]));
    assert_eq!(work.summary().work_units, 0);
    let cancel = WorkCancellation::default();
    let mut work = WorkMeter::new(ExecutionBudget::default(), cancel.clone()).unwrap();
    cancel.cancel();
    assert_eq!(file_evidence(postings, &looked, &mut work), None);
    assert_eq!(text_node_files(postings, forms, &mut work), None);
    assert_eq!(statistics([postings], forms, &mut work), None);
    assert_eq!(text_node_files(postings, &[], &mut work), None);
    assert_eq!(statistics([], forms, &mut work), None);
    assert!(
        work.summary()
            .partial_reasons
            .contains(&PartialReason::Cancelled)
    );
}

/// A symbol whose written forms are not prefixes of each other while one lowercase form is a
/// prefix of the other: `Http` and `HTTPClient` stay content forms, and `http` is the only path
/// form. Evidence, text-node sets and `df` equal a direct scan.
#[test]
fn forms_that_differ_by_case_equal_a_direct_scan() {
    let build = build();
    let t = term("Http-HTTPClient", TermKind::Symbol, &[]);
    let forms = TermForms::new(&t);
    assert!(forms.case_sensitive());
    assert_eq!(forms.content(), ["Http", "HTTPClient"]);
    assert_eq!(forms.path(), ["http"]);
    let (mut counted, mut df) = (false, 0);
    for shard in &build {
        let reader = &shard.reader;
        let want: Vec<(u32, TokenEvidence)> = (0..reader.file_count())
            .map(|o| (o, scan(reader, o, &t)))
            .filter(|(_, e)| e.any())
            .collect();
        counted |= want.iter().any(|(_, e)| e.count > 0);
        df += want.iter().filter(|(_, e)| e.count > 0 || e.path).count() as u64;
        let got = file_evidence(reader.token_postings(), &forms, &mut unlimited()).unwrap();
        assert_eq!(got, want);
        let files: Vec<u32> = want.iter().map(|(o, _)| *o).collect();
        let forms = std::slice::from_ref(&forms);
        let got = text_node_files(reader.token_postings(), forms, &mut unlimited()).unwrap();
        assert_eq!(got, files);
    }
    assert!(counted);
    let got = statistics(
        build.iter().map(|s| s.reader.token_postings()),
        std::slice::from_ref(&forms),
        &mut unlimited(),
    )
    .unwrap();
    assert_eq!(got.df, [df]);
}

#[test]
fn a_case_sensitive_term_scans_its_range_once() {
    let shard = charged_shard();
    let postings = shard.reader.token_postings();
    let looked = TermForms::new(&term("gammaRay", TermKind::Symbol, &[]));
    assert_eq!(looked.content(), ["gammaRay"]);
    assert_eq!(looked.path(), ["gammaray"]);
    // The block search reads the block's first key; the scan reads `a` to `g` and `gamma` below
    // the range, `gammaRay` in it and `go`, which ends it; the one list read is the content
    // posting of `gammaRay`.
    let mut work = unlimited();
    let got = file_evidence(postings, &looked, &mut work).unwrap();
    assert_eq!(got, [(0, tokens(1, false, false, false))]);
    assert_eq!(work.summary().work_units, 1 + 8 + 1 + 1 + 1);
}

const CONTENT_FIELDS: [TokenField; 2] = [TokenField::Content, TokenField::Declared];
const PATH_FIELDS: [TokenField; 2] = [TokenField::File, TokenField::Path];

/// A lookup that scans the content forms and then the path forms of a term, each in its own
/// range, with the charges of the token-postings lookups: the reference for the work of one
/// scan per path form. `fields` selects the lists read.
fn separate_scans(
    postings: corfedo_shard::TokenPostings<'_>,
    forms: &TermForms,
    fields: &[TokenField],
    meter: &mut WorkMeter,
) -> Option<()> {
    let scans: [(&[String], bool, &[TokenField]); 2] = [
        (forms.content(), true, &CONTENT_FIELDS),
        (forms.path(), false, &PATH_FIELDS),
    ];
    for (forms, written, scanned) in scans {
        let read: Vec<TokenField> = scanned
            .iter()
            .copied()
            .filter(|f| fields.contains(f))
            .collect();
        if read.is_empty() {
            continue;
        }
        for form in forms {
            let bound = postings.search_bound();
            if bound > 0 && !meter.spend(bound) {
                return None;
            }
            let mut keys = postings.prefixed(form.as_bytes());
            meter.refund(bound - keys.scanned());
            loop {
                let bound = keys.next_bound();
                if bound == 0 {
                    break;
                }
                if !meter.spend(bound) {
                    return None;
                }
                let before = keys.scanned();
                let entry = keys.next();
                meter.refund(bound - (keys.scanned() - before));
                let Some(entry) = entry else { break };
                if written && !entry.key.as_bytes().starts_with(form.as_bytes()) {
                    continue;
                }
                for field in &read {
                    if let Some(list) = entry.list(*field) {
                        let units = match list.files {
                            PostingList::Bitmap { words, .. } => words.len() as u64 / 8,
                            list => u64::from(list.len()),
                        };
                        if !meter.spend(units) {
                            return None;
                        }
                    }
                }
            }
        }
    }
    Some(())
}

/// Case-sensitive terms over shards where the two scans differ: a range read for path lists
/// only (`Gamma` in 256 paths), and several path forms with groups of content forms whose
/// ranges start in different blocks (`Alpha-Bravo-ALPHAX`).
fn charge_cases() -> Vec<(Fixture, Term)> {
    let gamma = fixture(
        identity(4, 4),
        0,
        1,
        (0..256)
            .map(|i| file(&format!("aaa/Gamma/{i:03}.txt"), "omega\n"))
            .collect(),
    );
    let fillers = (0..14u8)
        .flat_map(|i| {
            let c = char::from(b'a' + i);
            [format!("bet{c}"), format!("zz{c}")]
        })
        .collect::<Vec<_>>()
        .join(" ");
    let first = format!("Alpha {fillers} bqa bzz");
    let groups = fixture(
        identity(5, 5),
        0,
        1,
        (0..1600)
            .map(|i| {
                let path = char::from_u32(0x4e00 + i).unwrap().to_string();
                file(&path, if i == 0 { &first } else { "ALPHAX" })
            })
            .collect(),
    );
    vec![
        (charged_shard(), term("gammaRay", TermKind::Symbol, &[])),
        (gamma, term("Gamma", TermKind::Symbol, &[])),
        (groups, term("Alpha-Bravo-ALPHAX", TermKind::Symbol, &[])),
    ]
}

/// Under every work limit, a lookup that scanning the content and path forms separately
/// completes also completes, and with no more work units.
#[test]
fn one_scan_per_path_form_completes_within_the_work_of_separate_scans() {
    for (shard, t) in charge_cases() {
        let postings = shard.reader.token_postings();
        let forms = TermForms::new(&t);
        let words = u64::from(postings.universe()).div_ceil(64);
        let frequency = [TokenField::Content, TokenField::Path];
        let mut completed = 0;
        for limit in 1..2048 {
            let mut separate = meter(limit);
            let separate_done =
                separate_scans(postings, &forms, &TokenField::ALL, &mut separate).is_some();
            let mut merged = meter(limit);
            let merged_done = file_evidence(postings, &forms, &mut merged).is_some();
            assert!(
                !separate_done || merged_done,
                "{}: evidence, limit {limit}",
                t.text
            );
            if separate_done {
                completed += 1;
                assert!(merged.summary().work_units <= separate.summary().work_units);
            }
            let mut separate = meter(limit);
            let separate_done = separate.spend(words * 8)
                && separate_scans(postings, &forms, &frequency, &mut separate).is_some()
                && separate.spend(words);
            let mut merged = meter(limit);
            let merged_done =
                statistics([postings], std::slice::from_ref(&forms), &mut merged).is_some();
            assert!(
                !separate_done || merged_done,
                "{}: df, limit {limit}",
                t.text
            );
            if separate_done {
                assert!(merged.summary().work_units <= separate.summary().work_units);
            }
        }
        assert!(completed > 0, "{}", t.text);
    }
}
