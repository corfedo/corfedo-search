mod common;
use common::*;
use corfedo_query::*;
use corfedo_search::{plan::QueryPlan, *};
use std::collections::BTreeSet;

struct Seed(u64);
impl Seed {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as usize % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.next(items.len())]
    }
}

const TEXT: &[&str] = &[
    "a", "b", "c", "A", "B", "_", "1", "x", " ", "\n", "é", "É", "\u{212A}", "k", "ß", "ab", "abc",
    "_c1",
];
const LITERALS: &[&str] = &[
    "a", "b", "c", "A", "B", "_", "1", "x", " ", "é", "K", "k", "ß", "\\n",
];

fn atom(seed: &mut Seed, depth: usize) -> String {
    match seed.next(if depth == 0 { 6 } else { 9 }) {
        0..=2 => seed.pick(LITERALS).to_owned(),
        3 => seed
            .pick(&["[ab]", "[a-c]", "[^a]", ".", "\\w", "\\d", "[aé]", "[A_]"])
            .to_owned(),
        4 => seed.pick(&["^", "$", "\\b", "\\B", "(?m:^)"]).to_owned(),
        5 => seed.pick(&["abc", "_c1", "ab_", "b1x"]).to_owned(),
        6 => format!("({})", regex(seed, depth - 1)),
        7 => format!("(?i:{})", regex(seed, depth - 1)),
        _ => format!("(?:{}|{})", regex(seed, depth - 1), regex(seed, depth - 1)),
    }
}

fn regex(seed: &mut Seed, depth: usize) -> String {
    let branches = 1 + seed.next(if depth == 0 { 1 } else { 3 });
    (0..branches)
        .map(|_| {
            (0..1 + seed.next(4))
                .map(|_| {
                    let quantifier = match seed.next(12) {
                        0 => "?",
                        1 => "*",
                        2 => "+",
                        3 => "{2}",
                        4 => "{1,3}",
                        5 => "{0,2}",
                        _ => "",
                    };
                    format!("{}{quantifier}", atom(seed, depth))
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn page(engine: &SearchEngine, query: SearchAst) -> SearchPage {
    let mut request = request(engine, query.clone());
    request.options.page_size = 1000;
    engine
        .search(None, request, Cancellation::default())
        .unwrap_or_else(|e| panic!("{query:?}: {e:?}"))
}

#[test]
fn random_regexes_never_drop_a_matching_file() {
    let engine = SearchEngine::new();
    let mut seed = Seed(0x8e9e_c0de);
    let mut contents = Vec::new();
    let fixtures: Vec<_> = (1..=3u64)
        .map(|repo| {
            let files = (0..16)
                .map(|i| {
                    let text: String = (0..seed.next(48)).map(|_| seed.pick(TEXT)).collect();
                    let path = format!("r{repo}/f{i}.txt");
                    contents.push((path.clone(), text.clone()));
                    file(&path, &text)
                })
                .collect();
            fixture(identity(repo, u128::from(repo)), 0, 1, files)
        })
        .collect();
    install(&engine, &fixtures, 1);
    let mut checked = 0;
    let mut prefixes = 0;
    for _ in 0..600 {
        let pattern = regex(&mut seed, 2);
        let case = seed.next(2) == 0;
        if pattern.len() > MAX_PATTERN_BYTES {
            continue;
        }
        let Ok(oracle) = regex::bytes::RegexBuilder::new(&pattern)
            .case_insensitive(!case)
            .multi_line(true)
            .build()
        else {
            continue;
        };
        let query = SearchAst::Regex {
            pattern: pattern.clone(),
            field: None,
            case_mode: if case { CaseMode::Yes } else { CaseMode::No },
        };
        let Ok(plan) = QueryPlan::new(query.clone()) else {
            continue;
        };
        // A 3-byte string requires its quadgram prefix range or its tail gram.
        prefixes += usize::from(format!("{plan:?}").contains("Prefix("));
        let result = page(&engine, query);
        let expected: BTreeSet<String> = contents
            .iter()
            .filter(|(_, text)| oracle.is_match(text.as_bytes()))
            .map(|(path, _)| path.clone())
            .collect();
        assert!(result.next.is_none(), "{pattern:?}");
        assert_eq!(paths(&result), expected, "{pattern:?} case={case}");
        checked += 1;
    }
    assert!(checked > 500, "{checked} patterns checked");
    assert!(
        prefixes > 20,
        "{prefixes} patterns with 3-byte requirements"
    );
}

#[test]
fn inner_literal_regex_prunes_shards_without_a_prefix() {
    let engine = SearchEngine::new();
    let fixtures = [
        fixture(
            identity(1, 1),
            0,
            1,
            vec![file("a.c", "struct task_struct *t;\n")],
        ),
        fixture(identity(2, 2), 0, 1, vec![file("b.c", "int task;\n")]),
        fixture(identity(3, 3), 0, 1, vec![file("c.c", "return struct;\n")]),
    ];
    install(&engine, &fixtures, 1);
    for (pattern, pruned) in [
        (r"\w+_struct", 2),
        (r"(?i)TASK_\w+", 2),
        (r"[a-z]+(_struct|;\n)", 0),
        (r"colou?r", 3),
    ] {
        let result = page(
            &engine,
            SearchAst::Regex {
                pattern: pattern.into(),
                field: None,
                case_mode: CaseMode::Yes,
            },
        );
        assert_eq!(result.shards_pruned, pruned, "{pattern}");
    }
}

// An alternative whose text is interrupted by a repetition keeps the files that match it, also when the alternatives
// share a prefix that the regex parser factors out (case-insensitive patterns are factored more often).
#[test]
fn alternatives_with_repetitions_keep_their_files() {
    let engine = SearchEngine::new();
    let fixtures = [fixture(
        identity(1, 1),
        0,
        1,
        vec![
            file("loop.py", "self.stop = 0\nself.step += 1\n"),
            file("other.py", "self.status = 0\n"),
        ],
    )];
    install(&engine, &fixtures, 1);
    for pattern in [
        r"self\.stop.*=",
        r"self\.stop.*=|self\.step.*=",
        r"self\.stop.*0|self\.step.*0",
        r"self\.stop\b.*=|self\.step\s*(\+)?=",
        r"self\.st(?:op|ep).*=",
        r"self\.stop =|self\.step \+=",
        r"stop.*=|step.*=",
    ] {
        for case_mode in [CaseMode::Yes, CaseMode::No] {
            let result = page(
                &engine,
                SearchAst::Regex {
                    pattern: pattern.into(),
                    field: None,
                    case_mode,
                },
            );
            assert_eq!(
                paths(&result),
                BTreeSet::from(["loop.py".to_owned()]),
                "{pattern} {case_mode:?}"
            );
        }
    }
}

// ^ and $ match at line boundaries, as in Sourcegraph; \A and \z match at the file boundaries.
#[test]
fn line_anchors_match_at_every_line() {
    let engine = SearchEngine::new();
    let fixtures = [fixture(
        identity(1, 1),
        0,
        1,
        vec![
            file(
                "children.js",
                "'use strict';\ndescribe('children', () => {\n  it('works', () => {});\n});\n",
            ),
            file("inline.js", "x = describe('children');\n"),
        ],
    )];
    install(&engine, &fixtures, 1);
    for (pattern, expected) in [
        (r"^describe\(", vec!["children.js"]),
        (r"^\s+it\(", vec!["children.js"]),
        (r"\{$", vec!["children.js"]),
        (r"^x = describe\('children'\);$", vec!["inline.js"]),
        (r"\Adescribe\(", vec![]),
        (r"\A'use strict';$", vec!["children.js"]),
    ] {
        let result = page(
            &engine,
            SearchAst::Regex {
                pattern: pattern.into(),
                field: None,
                case_mode: CaseMode::Yes,
            },
        );
        let expected: BTreeSet<String> = expected.into_iter().map(str::to_owned).collect();
        assert_eq!(paths(&result), expected, "{pattern}");
    }
}
