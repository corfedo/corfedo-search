mod common;
use common::*;
use corfedo_search::*;

/// A file with the declarations extraction finds in it.
fn source(path: &str, language: &str, content: &str) -> corfedo_shard::FileInput {
    let mut f = file(path, content);
    f.language = language.into();
    f.symbols = corfedo_extract::LanguageRegistry::new()
        .extract(path, content.as_bytes())
        .unwrap()
        .symbols;
    f
}

fn usages(engine: &SearchEngine, name: &str) -> UsageRequest {
    let search = request(engine, corfedo_query::SearchAst::MatchAll);
    UsageRequest {
        scope: search.scope,
        builds: search.builds,
        name: name.into(),
        path: None,
        language: None,
        options: SearchOptions::default(),
        budget: search.budget,
        after: None,
    }
}

/// Each hit as its path and the text of its use ranges.
fn uses(page: &UsagePage, contents: &[(&str, &str)]) -> Vec<(String, Vec<String>)> {
    page.results
        .iter()
        .map(|hit| {
            let path = hit.file.path.as_str().to_owned();
            let content = contents.iter().find(|(p, _)| *p == path).unwrap().1;
            let ranges = hit.content_match.as_ref().unwrap().ranges.iter();
            let texts = ranges
                .map(|r| content[r.start() as usize..r.end() as usize].to_owned())
                .collect();
            (path, texts)
        })
        .collect()
}

const RUST: &str = "// Charge is documented here\n\
pub struct Payments;\n\
impl Payments {\n    pub fn Charge(&self) -> u32 { 1 }\n}\n\
fn run(p: Payments) -> u32 {\n    let label = \"Charge\";\n    p.Charge() + Charge_total + recharge()\n}\n";
const PYTHON: &str = "def run(service):\n    # Charge later\n    return service.Charge()\n";
const README: &str = "Call Charge to bill.\n";

fn engine() -> SearchEngine {
    let engine = SearchEngine::new();
    install(
        &engine,
        &[
            fixture(
                identity(1, 1),
                0,
                1,
                vec![
                    source("src/pay.rs", "rust", RUST),
                    source("README.md", "markdown", README),
                ],
            ),
            fixture(
                identity(2, 2),
                0,
                1,
                vec![source("app/run.py", "python", PYTHON)],
            ),
        ],
        1,
    );
    engine
}

const CONTENTS: &[(&str, &str)] = &[
    ("src/pay.rs", RUST),
    ("README.md", README),
    ("app/run.py", PYTHON),
];

#[test]
fn uses_are_identifier_tokens_outside_comments_strings_and_declarations() {
    let engine = engine();
    let page = engine
        .find_usages(usages(&engine, "Charge"), Cancellation::default())
        .unwrap();
    assert!(page.execution.complete());
    assert_eq!(page.next, None);
    assert_eq!(
        uses(&page, CONTENTS),
        [
            ("src/pay.rs".to_owned(), vec!["Charge".to_owned()]),
            ("app/run.py".to_owned(), vec!["Charge".to_owned()]),
        ]
    );
    let chunks = &page.results[0].content_match.as_ref().unwrap().chunks;
    assert!(chunks.iter().any(|c| c.content.contains("p.Charge()")));
    // Case-sensitive and whole tokens only.
    let lower = engine
        .find_usages(usages(&engine, "charge"), Cancellation::default())
        .unwrap();
    assert!(lower.results.is_empty());
}

#[test]
fn language_and_path_narrow_the_files() {
    let engine = engine();
    let mut request = usages(&engine, "Charge");
    request.language = Some("Python".into());
    let page = engine
        .find_usages(request, Cancellation::default())
        .unwrap();
    assert_eq!(uses(&page, CONTENTS).len(), 1);
    assert_eq!(page.results[0].file.path.as_str(), "app/run.py");
    let mut request = usages(&engine, "Charge");
    request.path = Some("^src/".into());
    let page = engine
        .find_usages(request, Cancellation::default())
        .unwrap();
    assert_eq!(page.results.len(), 1);
    assert_eq!(page.results[0].file.path.as_str(), "src/pay.rs");
}

#[test]
fn pages_continue_after_the_last_examined_file_in_position_order() {
    let engine = SearchEngine::new();
    let files: Vec<_> = (0..5)
        .map(|i| {
            source(
                &format!("src/m{i}.rs"),
                "rust",
                "fn f() { Target::new(); }\n",
            )
        })
        .collect();
    install(&engine, &[fixture(identity(1, 1), 0, 1, files)], 1);
    let mut request = usages(&engine, "Target");
    request.options.page_size = 2;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let page = engine
            .find_usages(request.clone(), Cancellation::default())
            .unwrap();
        pages += 1;
        assert!(page.results.len() <= 2);
        seen.extend(page.results.iter().map(|h| h.position));
        match page.next {
            Some(next) => request.after = Some(next),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen.len(), 5);
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn names_must_be_identifiers() {
    let engine = engine();
    for name in ["", "a b", "1abc", "pay.Charge", "a\"b"] {
        assert!(matches!(
            engine.find_usages(usages(&engine, name), Cancellation::default()),
            Err(SearchError::Invalid(_))
        ));
    }
}

#[test]
fn a_path_regex_that_does_not_run_is_a_query_error_before_the_builds_are_checked() {
    let engine = engine();
    for (pattern, expected) in [
        ("src/(", corfedo_query::ValidateError::InvalidRegex),
        ("", corfedo_query::ValidateError::EmptyLeaf),
    ] {
        let mut request = usages(&engine, "Charge");
        request.path = Some(pattern.into());
        request.builds.clear();
        assert!(
            matches!(
                engine.find_usages(request, Cancellation::default()),
                Err(SearchError::Query(error)) if error == expected
            ),
            "{pattern}"
        );
    }
}

#[test]
fn an_exhausted_budget_returns_a_partial_page() {
    let engine = engine();
    let mut request = usages(&engine, "Charge");
    request.budget.max_work_units = 64;
    let page = engine
        .find_usages(request.clone(), Cancellation::default())
        .unwrap();
    assert!(!page.execution.complete());
    assert!(page.results.is_empty());
    assert_eq!(page.next, None);
    // A continued scan that stops before its first file continues from the same position.
    let after = corfedo_model::FilePosition {
        repository_id: repo(1),
        partition: 0,
        file_ordinal: 0,
    };
    request.after = Some(after);
    let page = engine
        .find_usages(request, Cancellation::default())
        .unwrap();
    assert!(!page.execution.complete());
    assert_eq!(page.next, Some(after));
}

#[test]
fn the_type_an_impl_block_names_is_a_use() {
    let engine = engine();
    let page = engine
        .find_usages(usages(&engine, "Payments"), Cancellation::default())
        .unwrap();
    assert_eq!(
        uses(&page, CONTENTS),
        [(
            "src/pay.rs".to_owned(),
            vec!["Payments".to_owned(), "Payments".to_owned()]
        )]
    );
    let ranges = &page.results[0].content_match.as_ref().unwrap().ranges;
    assert_eq!(&RUST[ranges[0].start() as usize..][..14], "Payments {\n   ");
}
