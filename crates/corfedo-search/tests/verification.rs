mod common;
use common::*;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
#[test]
fn ascii_case_insensitive_content_retains_first_boundary_crossing_span() {
    let source = format!("{}éAbÉ tail éabÉ", "x".repeat(65534));
    let engine = SearchEngine::new();
    install(
        &engine,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("src/boundary.rs", &source)],
        )],
        1,
    );
    let page = run(
        &engine,
        SearchAst::Literal {
            text: "éaBÉ".into(),
            field: None,
            case_mode: CaseMode::No,
        },
    );
    assert!(page.next.is_none());
    assert_eq!(page.matched(), 1);
    assert_eq!(
        target(files(&page)[0]).range,
        ByteRange::new(65534, 65540).unwrap()
    );
    assert_eq!(
        run(
            &engine,
            SearchAst::Literal {
                text: "ÉaBé".into(),
                field: None,
                case_mode: CaseMode::No,
            }
        )
        .matched(),
        0
    );
}

#[test]
fn byte_verification_edges_case_punctuation_and_no_match() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/a.rs", "Alpha .NET beta Alpha"),
                file("src/b.rs", "alpha .net BETA"),
                file("src/c.rs", "unrelated"),
            ],
        )],
        1,
    );
    for (needle, mode, want) in [
        ("Alpha", CaseMode::Yes, 1),
        ("alpha", CaseMode::No, 2),
        (".NET", CaseMode::Yes, 1),
        (".net", CaseMode::No, 2),
        ("beta Alpha", CaseMode::Yes, 1),
        ("Alpha .NET beta Alpha", CaseMode::Yes, 1),
        ("unrelated extra", CaseMode::Yes, 0),
        ("Alphx", CaseMode::No, 0),
        ("unknown", CaseMode::Yes, 0),
    ] {
        let p = run(
            &e,
            SearchAst::Literal {
                text: needle.into(),
                field: None,
                case_mode: mode,
            },
        );
        assert_eq!(p.matched(), want, "{needle:?} {mode:?}");
        for h in files(&p) {
            let r = e
                .read_file(
                    &scope(&[1]),
                    &reference(&e, h),
                    Some(content::ReadRange::Bytes(target(h).range)),
                    1000,
                )
                .unwrap();
            assert_eq!(r.status, ReadStatus::Found);
            assert!(r.content.eq_ignore_ascii_case(needle.as_bytes()));
        }
    }
    assert!(
        e.search(
            None,
            request(
                &e,
                SearchAst::Literal {
                    text: String::new(),
                    field: None,
                    case_mode: CaseMode::Yes
                }
            ),
            Cancellation::default()
        )
        .is_err()
    );
    let p = run(
        &e,
        SearchAst::And(vec![
            SearchAst::MatchAll,
            SearchAst::Not(Box::new(literal_query("unknown"))),
        ]),
    );
    assert_eq!(p.matched(), 3);
}

#[test]
fn path_globs_have_portable_segment_and_recursive_semantics() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/a.rs", "a"),
                file("src/nested/b.rs", "a"),
                file("test.rs", "a"),
                file("src/ab.rs", "a"),
            ],
        )],
        1,
    );
    for (glob, want) in [
        ("src/*.rs", 2),
        ("src/**/*.rs", 3),
        ("src/?.rs", 1),
        ("test.rs", 1),
        ("missing*", 0),
    ] {
        assert_eq!(
            run(&e, SearchAst::Filter(FilterAst::PathGlob(glob.into()))).matched(),
            want,
            "{glob}"
        );
    }
}

#[test]
fn prepared_query_defaults_and_options_are_bounded() {
    let e = small();
    let ast = SearchAst::And(vec![
        literal_query("alpha"),
        literal_query("beta"),
        literal_query("alpha"),
    ]);
    let prepared = PreparedQuery::new(ast.clone()).unwrap();
    let mut q = request(&e, ast);
    q.query = QueryInput::Prepared(prepared);
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert_eq!(p.matched(), 1);
    for options in [
        SearchOptions {
            page_size: 0,
            ..Default::default()
        },
        SearchOptions {
            page_size: 1001,
            ..Default::default()
        },
        SearchOptions {
            snippet_bytes: 16385,
            ..Default::default()
        },
        SearchOptions {
            max_file_bytes: 0,
            ..Default::default()
        },
    ] {
        let mut q = request(&e, SearchAst::MatchAll);
        q.options = options;
        assert!(e.search(None, q, Cancellation::default()).is_err());
    }
}
