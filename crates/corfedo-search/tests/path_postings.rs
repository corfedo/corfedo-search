//! Path, filename, extension and glob leaves select candidates through path postings and
//! equal a full path scan.
mod common;
#[cfg(feature = "allocation-profile")]
#[path = "../src/measurements.rs"]
pub mod measurements;
use common::reference::substring_oracle as oracle;
#[allow(dead_code)]
#[path = "../src/plan/mod.rs"]
mod plan;
#[allow(dead_code, unused_imports)]
#[path = "../src/superindex/mod.rs"]
mod superindex;
use common::*;
use corfedo_model::*;
use corfedo_query::*;
pub use corfedo_search::{Cancellation, PermitSource, SearchEngine, SearchError, content};
use std::collections::BTreeSet;

#[test]
fn path_leaves_equal_a_full_path_scan_with_fewer_candidates_than_files() {
    let mut all = Vec::new();
    for dir in [
        "src/net",
        "src/io",
        "tests/unit",
        "docs/guide",
        "vendor/lib",
    ] {
        for name in ["client", "server", "handler", "Parser", "util"] {
            for extension in ["rs", "go", "md", "toml"] {
                for i in 0..4 {
                    all.push(format!("{dir}/{name}{i}.{extension}"));
                }
            }
        }
    }
    let f = fixture(
        identity(1, 1),
        0,
        1,
        all.iter().map(|p| file(p, "x\n")).collect(),
    );
    let engine = SearchEngine::new();
    install(&engine, std::slice::from_ref(&f), 1);
    let literal = |text: &str, field| SearchAst::Literal {
        text: text.into(),
        field: Some(field),
        case_mode: CaseMode::Auto,
    };
    for query in [
        literal("src/net/", Field::Path),
        literal("parser", Field::Path),
        literal("handler2", Field::Filename),
        literal("toml", Field::Extension),
        SearchAst::Filter(FilterAst::PathGlob("docs/**/*.md".into())),
        SearchAst::Filter(FilterAst::PathGlob("src/io/*.go".into())),
        SearchAst::Filter(FilterAst::PathRegex("^vendor/lib/util".into())),
        SearchAst::Regex {
            pattern: "(?i)tests/unit/PARSER[0-2]".into(),
            field: Some(Field::Path),
            case_mode: CaseMode::Yes,
        },
        SearchAst::And(vec![
            literal("server", Field::Path),
            literal("go", Field::Extension),
        ]),
    ] {
        let expected: BTreeSet<_> = all
            .iter()
            .filter(|path| {
                oracle::evaluate(
                    &query,
                    &oracle::OracleFile {
                        path: path.to_string(),
                        content: "x\n".into(),
                        language: "rust".into(),
                        symbols: vec![],
                    },
                )
                .matched
            })
            .cloned()
            .collect();
        assert!(!expected.is_empty(), "{query:?}");
        let mut request = request(&engine, query.clone());
        request.options.page_size = 1000;
        let page = engine
            .search(None, request, Cancellation::default())
            .unwrap();
        assert_eq!(paths(&page), expected, "{query:?}");

        let plan = plan::QueryPlan::new(query.clone()).unwrap();
        let mut context = plan.shard_context(&f.reader);
        let mut meter =
            WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
        let candidates = plan.candidates(&mut context, &mut meter).unwrap().files;
        let candidates: BTreeSet<_> = candidates
            .iter()
            .map(|i| f.reader.file(i).path().to_owned())
            .collect();
        assert!(candidates.is_superset(&expected), "{query:?}");
        assert!(
            candidates.len() < all.len() / 2,
            "{query:?}: {} candidates of {} files",
            candidates.len(),
            all.len()
        );
    }
}
