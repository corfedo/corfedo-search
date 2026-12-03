//! Token postings: evidence against a direct token-start scan, lookups across blocks, the exact
//! byte format, the encoded bound and admission rejections.
mod common;
use common::*;
use corfedo_query::token_start;
use corfedo_shard::*;
use std::collections::{BTreeMap, BTreeSet};

/// Deterministic pseudo-random numbers.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// A term's content count per file: the sum of the content counts of the keys that start with
/// any of `forms` (each key once), as [`TokenPostings::lookup`] matches them; `(file, count)` in
/// ordinal order, counts above zero.
fn term_counts(tokens: TokenPostings, forms: &[&[u8]], case: bool) -> Vec<(u32, u32)> {
    let mut seen = BTreeSet::new();
    let mut counts: BTreeMap<u32, u32> = BTreeMap::new();
    for form in forms {
        for m in tokens.lookup(TokenField::Content, form, case) {
            if !seen.insert(m.key.as_bytes().to_vec()) {
                continue;
            }
            for (file, count) in m.list.content() {
                let total = counts.entry(file).or_default();
                *total = total.saturating_add(count);
            }
        }
    }
    counts.into_iter().filter(|(_, count)| *count > 0).collect()
}

/// The files with a content count above zero or path evidence for a term of `forms`, in ordinal
/// order: the union of the content lists of the keys that start with a form (as written when
/// `case`) and of the path lists of the keys that start with a form, folded.
fn evidence_files(tokens: TokenPostings, forms: &[&[u8]], case: bool) -> Vec<u32> {
    let mut files = BTreeSet::new();
    for form in forms {
        for (field, case) in [(TokenField::Content, case), (TokenField::Path, false)] {
            for m in tokens.lookup(field, form, case) {
                files.extend(m.list.files.iter());
            }
        }
    }
    files.into_iter().collect()
}

const WORDS: [&str; 22] = [
    "fooBar",
    "FooBar",
    "FOO_BAR",
    "foo_bar",
    "HTTPServer",
    "httpServer",
    "parse2Json",
    "x2y",
    "__init__",
    "héllo",
    "naïveCount",
    "Ünïcode",
    "retry_backoff_policy_with_jitter_and_limits",
    "RetryBackoffPolicyWithJitterAndLimitsForever",
    "a",
    "ab",
    "abc",
    "ABC",
    "aBc",
    "count",
    "Count",
    "COUNT",
];
const SEPARATORS: [&str; 8] = [" ", "(", ")", ".", "\n", "::", "->", "-"];

fn generated(rng: &mut Rng, files: usize) -> Vec<FileInput> {
    let dirs = ["src", "lib/Core", "Docs", "tests", "pkg/http_server"];
    let names = [
        "FooBar.rs",
        "foo_bar.test.ts",
        "HTTPServer.go",
        ".hidden.yml",
        "parse2Json.py",
        "Count.java",
        "naïve.rs",
        "x.y.z.rs",
    ];
    (0..files)
        .map(|i| {
            let mut text = String::new();
            for _ in 0..rng.below(40) {
                let word = rng.pick(&WORDS);
                match rng.below(6) {
                    0 => text.push_str(&format!("fn {word}() {{}}\n")),
                    1 => text.push_str(&format!("struct {word};\nimpl {word} {{}}\n")),
                    2 => {
                        // Repeated tokens.
                        for _ in 0..rng.below(4) + 2 {
                            text.push_str(word);
                            text.push(' ');
                        }
                    }
                    _ => {
                        text.push_str(word);
                        text.push_str(rng.pick(&SEPARATORS));
                    }
                }
            }
            let path = format!("{}/{i}/{}", rng.pick(&dirs), rng.pick(&names));
            let mut file = input(&path, &text);
            if rng.below(8) == 0 {
                file.class = FileClass::Stored;
                file.symbols.clear();
            }
            file
        })
        .collect()
}

/// The number of token starts of `text` where `form` begins, as written when `case`.
fn scan(text: &[u8], form: &[u8], case: bool) -> u32 {
    (0..text.len())
        .filter(|&i| {
            token_start(text, i)
                && text.len() - i >= form.len()
                && if case {
                    &text[i..i + form.len()] == form
                } else {
                    text[i..i + form.len()].eq_ignore_ascii_case(form)
                }
        })
        .count() as u32
}

/// The texts of each field of every file, in [`TokenField::ALL`] order.
fn field_texts(reader: &ShardReader, file: u32) -> [Vec<Vec<u8>>; 4] {
    let f = reader.file(file);
    let content = if f.stored() {
        vec![]
    } else {
        vec![f.content().to_vec()]
    };
    let declared = f
        .symbols()
        .map(|s| reader.symbol(s))
        .filter(|s| s.declares_name())
        .map(|s| s.name_bytes().to_vec())
        .collect();
    let path = f.path();
    let stem = corfedo_scoring::path_stem(path).to_vec();
    [
        content,
        declared,
        vec![stem],
        vec![path.as_bytes().to_vec()],
    ]
}

/// Per field, the files with evidence for `form` and, for content, their counts.
fn oracle(reader: &ShardReader, form: &[u8], case: bool) -> [BTreeMap<u32, u32>; 4] {
    let mut out: [BTreeMap<u32, u32>; 4] = Default::default();
    for file in 0..reader.file_count() {
        for (field, texts) in field_texts(reader, file).iter().enumerate() {
            let n: u32 = texts.iter().map(|t| scan(t, form, case)).sum();
            if n > 0 {
                out[field].insert(file, if field == 0 { n } else { 1 });
            }
        }
    }
    out
}

fn looked_up(tokens: TokenPostings<'_>, form: &[u8], case: bool) -> [BTreeMap<u32, u32>; 4] {
    let mut out: [BTreeMap<u32, u32>; 4] = Default::default();
    for (i, field) in TokenField::ALL.into_iter().enumerate() {
        for m in tokens.lookup(field, form, case) {
            let key = m.key.as_bytes();
            assert!(
                key.len() >= form.len()
                    && if case {
                        key.starts_with(form)
                    } else {
                        key[..form.len()].eq_ignore_ascii_case(form)
                    },
                "{key:?} for {form:?}"
            );
            if field == TokenField::Content {
                for (file, count) in m.list.content() {
                    *out[i].entry(file).or_default() += count;
                }
            } else {
                assert_eq!(m.list.counts().count(), 0);
                for file in m.list.files.iter() {
                    out[i].insert(file, 1);
                }
            }
        }
    }
    out
}

fn forms() -> BTreeSet<Vec<u8>> {
    let mut forms = BTreeSet::new();
    for word in WORDS
        .iter()
        .flat_map(|w| w.split(|c: char| !c.is_ascii_alphanumeric() && c != '_'))
        .chain([
            "src", "lib", "core", "Docs", "http", "server", "Json", "test", "zzz", "q",
        ])
    {
        let bytes = word.as_bytes();
        for len in [1, 2, 3, 5, bytes.len()] {
            let form = &bytes[..len.min(bytes.len()).min(32)];
            if form.is_empty() {
                continue;
            }
            forms.insert(form.to_vec());
            forms.insert(form.to_ascii_lowercase());
            forms.insert(form.to_ascii_uppercase());
        }
    }
    forms
}

#[test]
fn evidence_equals_a_token_start_scan_of_every_field() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for round in 0..4 {
        let bytes =
            encode_shard(&header(), generated(&mut rng, 12 + round * 10), records()).unwrap();
        let reader = open(&bytes).unwrap();
        verify_artifact_semantics(&bytes).unwrap();
        let tokens = reader.token_postings();
        assert!(tokens.key_count() > TOKEN_BLOCK_KEYS, "round {round}");
        for form in forms() {
            for case in [false, true] {
                let expected = oracle(&reader, &form, case);
                assert_eq!(
                    looked_up(tokens, &form, case),
                    expected,
                    "round {round} form {:?} case {case}",
                    String::from_utf8_lossy(&form)
                );
                let counts: Vec<(u32, u32)> = expected[0].iter().map(|(f, c)| (*f, *c)).collect();
                assert_eq!(term_counts(tokens, &[&form], case), counts);
                let files: Vec<u32> = expected[0]
                    .keys()
                    .chain(oracle(&reader, &form, false)[3].keys())
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                assert_eq!(evidence_files(tokens, &[&form], case), files);
            }
        }
        // A term of several forms counts each position once, and a key that two forms start
        // once.
        for (forms, case) in [
            (vec![&b"foo"[..], b"bar", b"http"], false),
            (vec![&b"Foo"[..], b"Bar"], true),
            (vec![&b"retry"[..], b"retry_backoff"], false),
        ] {
            let mut expected: BTreeMap<u32, u32> = BTreeMap::new();
            for file in 0..reader.file_count() {
                let Some(content) = field_texts(&reader, file)[0].pop() else {
                    continue;
                };
                let n = (0..content.len())
                    .filter(|&i| {
                        token_start(&content, i)
                            && forms.iter().any(|f| {
                                content.len() - i >= f.len()
                                    && if case {
                                        &content[i..i + f.len()] == *f
                                    } else {
                                        content[i..i + f.len()].eq_ignore_ascii_case(f)
                                    }
                            })
                    })
                    .count() as u32;
                if n > 0 {
                    expected.insert(file, n);
                }
            }
            assert_eq!(
                term_counts(tokens, &forms, case),
                expected.into_iter().collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn keys_are_the_token_starts_of_identifier_runs_cut_at_32_bytes() {
    let mut keys = Vec::new();
    let text = b"fooBar HTTPServer __init__ h\xc3\xa9llo x2y a-b retry_backoff_policy_with_jitter_and_limits";
    token_keys(text, |start, len| keys.push(&text[start..start + len]));
    let expected: Vec<&[u8]> = vec![
        b"fooBar",
        b"Bar",
        b"HTTPServer",
        b"Server",
        b"__init__",
        b"_init__",
        b"init__",
        b"_",
        b"h",
        b"llo",
        b"x2y",
        b"2y",
        b"y",
        b"a",
        b"b",
        b"retry_backoff_policy_with_jitter",
        b"backoff_policy_with_jitter_and_l",
        b"policy_with_jitter_and_limits",
        b"with_jitter_and_limits",
        b"jitter_and_limits",
        b"and_limits",
        b"limits",
    ];
    assert_eq!(keys, expected);
}

/// Every case variant of `abcde`, ten keys before them and five after.
fn case_variants() -> Vec<Vec<u8>> {
    let mut keys: Vec<Vec<u8>> = (0..32u32)
        .map(|bits| {
            b"abcde"
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    if bits >> i & 1 == 1 {
                        b.to_ascii_uppercase()
                    } else {
                        *b
                    }
                })
                .collect()
        })
        .collect();
    keys.extend((0..10).map(|i| format!("aa{i}").into_bytes()));
    keys.extend((0..5).map(|i| format!("abcdf{i}").into_bytes()));
    keys.sort_by(|a, b| token_key_order(a, b));
    keys
}

#[test]
fn lookup_finds_folded_equal_keys_that_span_blocks() {
    let keys = case_variants();
    let universe = keys.len() as u32;
    let bytes = encode_tokens(universe, |e| {
        for (i, key) in keys.iter().enumerate() {
            e.push(
                key,
                TokenField::Content,
                std::iter::once((i as u32, i as u32 + 1)),
            );
        }
    })
    .unwrap();
    let tokens = TokenPostings::open(&bytes, universe).unwrap();
    let content = vec![Some(u32::MAX); universe as usize];
    tokens.validate(content, [u64::MAX, 0, 0, 0]).unwrap();
    assert_eq!(tokens.key_count(), 47);
    let variants: Vec<u32> = (10..42).collect();
    // The variants are keys 10 to 41, in blocks 0, 1 and 2; block 1 starts with a variant.
    for (form, case, expected) in [
        (&b"abcde"[..], false, variants.clone()),
        (b"ABCDE", false, variants.clone()),
        (b"abcd", false, (10..47).collect()),
        (b"abc", true, (38..47).collect()),
        (
            b"aBcDe",
            true,
            vec![keys.iter().position(|k| k == b"aBcDe").unwrap() as u32],
        ),
        (b"abcdef", false, vec![]),
        (b"abcdf", false, (42..47).collect()),
        (b"a", false, (0..47).collect()),
        (b"aa5", false, vec![5]),
        (b"b", false, vec![]),
        (b"0", false, vec![]),
    ] {
        let found: Vec<u32> = tokens
            .lookup(TokenField::Content, form, case)
            .flat_map(|m| m.list.files.iter().collect::<Vec<_>>())
            .collect();
        assert_eq!(
            found,
            expected,
            "{:?} {case}",
            String::from_utf8_lossy(form)
        );
        for m in tokens.lookup(TokenField::Content, form, case) {
            let file = m.list.files.iter().next().unwrap();
            assert_eq!(m.key.as_bytes(), keys[file as usize]);
            assert_eq!(m.list.counts().collect::<Vec<_>>(), vec![file + 1]);
        }
        assert_eq!(tokens.lookup(TokenField::Path, form, case).count(), 0);
    }
    let entries: Vec<Vec<u8>> = tokens
        .entries()
        .map(|e| e.key.as_bytes().to_vec())
        .collect();
    assert_eq!(entries, keys);
}

/// A section from raw parts: the header, the blocks, the body, zero padding and the arena.
fn raw(
    universe: u32,
    key_count: u32,
    posting_count: u64,
    blocks: &[(u32, u32)],
    body: &[u8],
    arena: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [
        universe,
        key_count,
        16,
        32,
        body.len() as u32,
        arena.len() as u32,
    ] {
        out.extend(v.to_le_bytes());
    }
    out.extend(posting_count.to_le_bytes());
    for (b, a) in blocks {
        out.extend(b.to_le_bytes());
        out.extend(a.to_le_bytes());
    }
    out.extend(body);
    out.resize(out.len().next_multiple_of(8), 0);
    out.extend(arena);
    out
}

/// A searched file `a.rs` of 8 bytes (`ab ac ab`) and a stored file `b.lock`.
fn base_shard() -> Vec<u8> {
    encode_shard(
        &header(),
        vec![
            input("a.rs", "ab ac ab"),
            FileInput {
                class: FileClass::Stored,
                ..input("b.lock", "ab")
            },
        ],
        records(),
    )
    .unwrap()
}
// Key `ab`: content of file 0 counted twice; key `ac`: content of file 0 counted once and the
// path of file 1.
const BODY: [u8; 13] = [2, b'a', b'b', 1, 0, 1, 1, 1, b'c', 9, 0, 1, 1];
const ARENA: [u8; 2] = [2, 1];
fn with(section: Vec<u8>) -> Vec<u8> {
    replace(&base_shard(), 11, section)
}

fn rejected(section: Vec<u8>) {
    assert!(admit(&with(section)).is_err());
}

#[test]
fn the_section_layout_is_exact() {
    let section = raw(2, 2, 3, &[(0, 0)], &BODY, &ARENA);
    let encoded = encode_tokens(2, |e| {
        e.push(b"ab", TokenField::Content, std::iter::once((0, 2)));
        e.push(b"ac", TokenField::Content, std::iter::once((0, 1)));
        e.push(b"ac", TokenField::Path, std::iter::once((1, 0)));
    })
    .unwrap();
    assert_eq!(encoded, section);
    assert_eq!(section.len(), 56 + 2);
    let bytes = with(section);
    let reader = open(&bytes).unwrap();
    let tokens = reader.token_postings();
    assert_eq!(term_counts(tokens, &[b"a"], false), vec![(0, 3)]);
    assert_eq!(evidence_files(tokens, &[b"ac"], false), vec![0, 1]);
    // Without keys the section is its header.
    let empty = encode_tokens(2, |_| {}).unwrap();
    assert_eq!(empty, raw(2, 0, 0, &[], &[], &[]));
    assert_eq!(empty.len(), 32);
    assert!(admit(&with(empty)).is_ok());
}

#[test]
fn lists_follow_the_representation_rule_and_blocks_hold_16_keys() {
    // 130 files: a bitmap is 24 bytes, so a list of 24 files is a LIST and one of 25 a BITMAP.
    let lists = |n: u32| (0..n).map(|f| (f, 1));
    let encoded = encode_tokens(130, |e| {
        for k in 0..17u32 {
            let key = format!("k{k:02}");
            e.push(
                key.as_bytes(),
                TokenField::Content,
                lists(if k == 0 { 24 } else { 25 }),
            );
        }
    })
    .unwrap();
    let tokens = TokenPostings::open(&encoded, 130).unwrap();
    let content = vec![Some(17); 130];
    tokens.validate(content, [u64::MAX; 4]).unwrap();
    // Two blocks; the second starts at the 17th key, whose whole key is in the body.
    let body_at = 32 + 2 * 8;
    let second = u32::from_le_bytes(encoded[40..44].try_into().unwrap()) as usize;
    assert_eq!(
        &encoded[body_at + second..body_at + second + 4],
        &[3, b'k', b'1', b'6']
    );
    // The first key: `k00`, mask 1, LIST of 24 files in 24 bytes, 24 counts.
    assert_eq!(
        &encoded[body_at..body_at + 9],
        &[3, b'k', b'0', b'0', 1, 240, 24, 24, 24]
    );
    // The second: shared 2, rest `1`, mask 1, BITMAP of 25 files, 25 counts.
    assert_eq!(
        &encoded[body_at + 9..body_at + 9 + 7],
        &[2, 1, b'1', 1, 241, 25, 25]
    );
    assert!(TokenPostings::open(&encoded, 129).is_err());
}

#[test]
fn admission_checks_the_header() {
    assert!(admit(&with(raw(2, 2, 3, &[(0, 0)], &BODY, &ARENA))).is_ok());
    let header = |at: usize, value: u32| {
        let mut s = raw(2, 2, 3, &[(0, 0)], &BODY, &ARENA);
        s[at..at + 4].copy_from_slice(&value.to_le_bytes());
        let bytes = with(s);
        assert!(open_only(&bytes).is_err(), "offset {at}");
        assert!(admit(&bytes).is_err(), "offset {at}");
    };
    header(0, 3); // universe
    header(8, 8); // block_keys
    header(12, 31); // key_limit
    header(16, 20); // body_len
    header(20, 3); // arena_len
    header(4, 17); // key_count: a second block header
    // Keys without postings and postings without keys.
    rejected(raw(2, 0, 3, &[], &[], &[]));
    rejected(raw(2, 2, 0, &[(0, 0)], &BODY, &ARENA));
    // A trailing byte.
    let mut long = raw(2, 2, 3, &[(0, 0)], &BODY, &ARENA);
    long.push(0);
    rejected(long);
}

#[test]
fn admission_checks_padding_offsets_and_tiling() {
    let mut padding = raw(2, 2, 3, &[(0, 0)], &BODY, &ARENA);
    padding[32 + 8 + BODY.len()] = 1;
    let bytes = with(padding);
    assert!(open_only(&bytes).is_ok());
    assert!(admit(&bytes).is_err());
    rejected(raw(2, 2, 3, &[(1, 0)], &BODY, &ARENA));
    rejected(raw(2, 2, 3, &[(0, 1)], &BODY, &ARENA));
    // A body byte or an arena byte beyond the keys.
    let mut body = BODY.to_vec();
    body.push(0);
    rejected(raw(2, 2, 3, &[(0, 0)], &body, &ARENA));
    rejected(raw(2, 2, 3, &[(0, 0)], &BODY, &[2, 1, 1]));
    // The posting count.
    rejected(raw(2, 2, 4, &[(0, 0)], &BODY, &ARENA));
}

#[test]
fn admission_checks_varints_and_keys() {
    let variant = |body: &[u8]| raw(2, 2, 3, &[(0, 0)], body, &ARENA);
    // A rest length of two in two bytes.
    rejected(variant(&[
        0x82, 0, b'a', b'b', 1, 0, 1, 1, 1, b'c', 9, 0, 1, 1,
    ]));
    // Key bytes outside `[A-Za-z0-9_]`.
    rejected(variant(&[2, b'a', b'-', 1, 0, 1, 1, 1, b'c', 9, 0, 1, 1]));
    rejected(variant(&[2, b'a', 0xc3, 1, 0, 1, 1, 1, b'c', 9, 0, 1, 1]));
    // An empty key.
    rejected(raw(
        2,
        2,
        3,
        &[(0, 0)],
        &[0, 1, 0, 1, 1, 2, b'a', b'c', 9, 0, 1, 1],
        &ARENA,
    ));
    // A key of 33 bytes.
    let mut long = vec![33];
    long.extend([b'a'; 33]);
    long.extend([1, 0, 1]);
    rejected(raw(2, 1, 1, &[(0, 0)], &long, &[1]));
    let mut limit = vec![32];
    limit.extend([b'a'; 32]);
    limit.extend([1, 0, 1]);
    assert!(admit(&with(raw(2, 1, 1, &[(0, 0)], &limit, &[1]))).is_ok());
    // Not the longest shared prefix: `ac` written as shared 0, rest `ac`.
    rejected(variant(&[
        2, b'a', b'b', 1, 0, 1, 0, 2, b'a', b'c', 9, 0, 1, 1,
    ]));
    // A shared prefix longer than the previous key.
    rejected(variant(&[2, b'a', b'b', 1, 0, 1, 3, 1, b'c', 9, 0, 1, 1]));
}

#[test]
fn admission_checks_key_order() {
    let pair = |first: &[u8], second: &[u8]| {
        let shared = first.iter().zip(second).take_while(|(a, b)| a == b).count();
        let mut body = vec![first.len() as u8];
        body.extend(first);
        body.extend([1, 0, 1, shared as u8, (second.len() - shared) as u8]);
        body.extend(&second[shared..]);
        body.extend([1, 0, 1]);
        with(raw(2, 2, 2, &[(0, 0)], &body, &[1, 1]))
    };
    assert!(admit(&pair(b"ab", b"ac")).is_ok());
    // Folded order first: `a` before `B`, though `B` is below `a` bytewise.
    assert!(admit(&pair(b"a", b"B")).is_ok());
    assert!(admit(&pair(b"B", b"a")).is_err());
    // Then bytes: `AB` before `Ab` before `ab`.
    assert!(admit(&pair(b"AB", b"Ab")).is_ok());
    assert!(admit(&pair(b"ab", b"Ab")).is_err());
    // A prefix first.
    assert!(admit(&pair(b"ab", b"abc")).is_ok());
    assert!(admit(&pair(b"abc", b"ab")).is_err());
    // Distinct keys.
    assert!(admit(&pair(b"ab", b"ab")).is_err());
    // Across blocks: 16 keys `b00` to `b15`, then `c`, or `a` in its place.
    let blocks = |last: &[u8]| {
        let shard =
            encode_shard(&header(), vec![input("a.txt", &"x".repeat(64))], records()).unwrap();
        let mut keys: Vec<Vec<u8>> = (0..16).map(|k| format!("b{k:02}").into_bytes()).collect();
        keys.push(last.to_vec());
        let (mut body, mut second) = (vec![], 0);
        for (i, key) in keys.iter().enumerate() {
            let shared = if i % 16 == 0 {
                second = body.len() as u32;
                body.push(key.len() as u8);
                0
            } else {
                let shared = keys[i - 1]
                    .iter()
                    .zip(key)
                    .take_while(|(a, b)| a == b)
                    .count();
                body.extend([shared as u8, (key.len() - shared) as u8]);
                shared
            };
            body.extend(&key[shared..]);
            body.extend([1, 0, 1]);
        }
        let section = raw(1, 17, 17, &[(0, 0), (second, 16)], &body, &[1; 17]);
        replace(&shard, 11, section)
    };
    assert!(admit(&blocks(b"c")).is_ok());
    assert!(admit(&blocks(b"a")).is_err());
}

#[test]
fn admission_checks_masks_lists_and_counts() {
    let variant = |body: &[u8], arena: &[u8]| raw(2, 2, 3, &[(0, 0)], body, arena);
    // A zero mask and a mask bit outside the four fields.
    rejected(raw(2, 1, 1, &[(0, 0)], &[2, b'a', b'b', 0], &[]));
    rejected(raw(2, 1, 1, &[(0, 0)], &[2, b'a', b'b', 17, 0, 1, 0], &[1]));
    // An ordinal at the universe.
    rejected(variant(
        &[2, b'a', b'b', 1, 2, 1, 1, 1, b'c', 9, 0, 1, 1],
        &ARENA,
    ));
    // Content of the stored file.
    rejected(variant(
        &[2, b'a', b'b', 1, 1, 1, 1, 1, b'c', 9, 0, 1, 1],
        &ARENA,
    ));
    // A count of zero, two counts for one posting and a count length that misses the count.
    rejected(variant(&BODY, &[0, 1]));
    rejected(variant(
        &[2, b'a', b'b', 1, 0, 2, 1, 1, b'c', 9, 0, 1, 1],
        &[2, 1, 1, 1],
    ));
    rejected(variant(
        &[2, b'a', b'b', 1, 0, 0, 1, 1, b'c', 9, 0, 1, 1],
        &[1],
    ));
    // `{0, 1}` is a PAIR, and neither a LIST nor a BITMAP.
    let pair = [2, b'a', b'b', 8, 192, 0, 0, 0];
    assert!(admit(&with(raw(2, 1, 2, &[(0, 0)], &pair, &[]))).is_ok());
    let list = [2, b'a', b'b', 8, 240, 2, 2];
    rejected(raw(2, 1, 2, &[(0, 0)], &list, &[0, 0]));
    let bitmap = [2, b'a', b'b', 8, 241, 2];
    rejected(raw(2, 1, 2, &[(0, 0)], &bitmap, &[3, 0, 0, 0, 0, 0, 0, 0]));
    // A LIST of one file in place of SINGLE.
    rejected(raw(
        2,
        1,
        1,
        &[(0, 0)],
        &[2, b'a', b'b', 8, 240, 1, 1],
        &[1],
    ));
}

#[test]
fn admission_bounds_counts_by_content_and_postings_by_field_bytes() {
    // `a.rs` has 8 bytes of content: counts summing to 8 pass, 9 fail.
    let counts = |first: u8, second: u8| raw(2, 2, 3, &[(0, 0)], &BODY, &[first, second]);
    assert!(admit(&with(counts(7, 1))).is_ok());
    rejected(counts(8, 1));
    // The path field of the shard has `a.rs` and `b.lock`: 10 bytes. Eleven path postings of
    // file 0 under distinct keys fail, ten pass.
    let paths = |n: u8| {
        let mut body = vec![];
        for k in 0..n {
            if k == 0 {
                body.extend([2, b'p', b'a']);
            } else {
                body.extend([1, 1, b'a' + k]);
            }
            body.extend([8, 0]);
        }
        with(raw(2, u32::from(n), u64::from(n), &[(0, 0)], &body, &[]))
    };
    assert!(admit(&paths(10)).is_ok());
    assert!(admit(&paths(11)).is_err());
    // Declared names: the shard declares none, so one declared posting fails.
    rejected(raw(2, 1, 1, &[(0, 0)], &[2, b'a', b'b', 2, 0], &[]));
    // The file field: stems `a` and `b`, two bytes.
    let stems = |n: u8| {
        let mut body = vec![];
        for k in 0..n {
            if k == 0 {
                body.extend([2, b's', b'a']);
            } else {
                body.extend([1, 1, b'a' + k]);
            }
            body.extend([4, 0]);
        }
        with(raw(2, u32::from(n), u64::from(n), &[(0, 0)], &body, &[]))
    };
    assert!(admit(&stems(2)).is_ok());
    assert!(admit(&stems(3)).is_err());
}

#[test]
fn semantic_verification_rebuilds_the_section() {
    let bytes = encode_shard(
        &header(),
        vec![
            input("a.rs", "fn alphaBeta() {}\n"),
            input("b.rs", "alpha beta\n"),
        ],
        records(),
    )
    .unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let reader = open(&bytes).unwrap();
    let tokens = reader.token_postings();
    // The same lists with one content posting moved to the other file pass admission.
    let entries: Vec<_> = tokens.entries().collect();
    let changed = encode_tokens(2, |e| {
        for entry in &entries {
            for field in TokenField::ALL {
                let Some(list) = entry.list(field) else {
                    continue;
                };
                let mut postings: Vec<(u32, u32)> = if field == TokenField::Content {
                    list.content().collect()
                } else {
                    list.files.iter().map(|f| (f, 0)).collect()
                };
                if entry.key.as_bytes() == b"alphaBeta" && field == TokenField::Content {
                    postings = vec![(1, 1)];
                }
                e.push(entry.key.as_bytes(), field, postings.into_iter());
            }
        }
    })
    .unwrap();
    let changed = replace(&bytes, 11, changed);
    assert!(admit(&changed).is_ok());
    assert!(verify_artifact_semantics(&changed).is_err());
}

#[test]
fn the_encoded_section_is_within_the_entry_bound() {
    // Each posting is one (field, key) entry of a file; the section is at most its key bytes
    // and 32 bytes per entry, its header and the arena's alignment.
    let mut rng = Rng(7);
    let mut inputs = generated(&mut rng, 30);
    // A file of distinct keys and one of single-file keys stress the per-key cost.
    let distinct: String = (0..2000).map(|i| format!("k{i} ")).collect();
    inputs.push(input("distinct.txt", &distinct));
    for (i, word) in WORDS.iter().enumerate() {
        inputs.push(input(&format!("single/{i}.txt"), word));
    }
    let bytes = encode_shard(&header(), inputs, records()).unwrap();
    let reader = open(&bytes).unwrap();
    let tokens = reader.token_postings();
    let bound: u64 = tokens
        .entries()
        .map(|e| {
            TokenField::ALL
                .iter()
                .filter_map(|f| e.list(*f))
                .map(|l| u64::from(l.files.len()) * (e.key.as_bytes().len() as u64 + 32))
                .sum::<u64>()
        })
        .sum();
    assert!(tokens.byte_len() as u64 <= bound + 32 + 7);
}
