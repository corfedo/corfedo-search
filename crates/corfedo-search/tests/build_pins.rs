mod common;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::{CaseMode, FilterAst, PreparedQuery, SearchAst, SymbolNameMatcher};
use corfedo_search::{content::ListTreeRequest, *};

#[test]
fn explicit_build_validation_and_exact_attempt_reads() {
    let engine = small();
    let valid = request(&engine, SearchAst::MatchAll);
    let mut empty = valid.clone();
    empty.builds.clear();
    assert!(matches!(
        engine.search(None, empty, Default::default()),
        Err(SearchError::Invalid(_))
    ));
    let mut duplicate = valid.clone();
    duplicate.builds.push(duplicate.builds[0]);
    assert!(matches!(
        engine.search(None, duplicate, Default::default()),
        Err(SearchError::Invalid(_))
    ));
    let mut outside = valid.clone();
    outside.builds[0].repository_id = repo(99);
    assert!(matches!(
        engine.search(None, outside, Default::default()),
        Err(SearchError::OutOfScope)
    ));
    let page = engine
        .search(None, valid.clone(), Default::default())
        .unwrap();
    let hit = files(&page)[0];
    for build in [
        identity(1, 99).build,
        BuildAttemptIdentity {
            attempt: BuildAttemptNumber::new(2).unwrap(),
            ..valid.builds[0].build
        },
    ] {
        let mut stale = valid.clone();
        stale.builds[0].build = build;
        assert!(matches!(
            engine.search(None, stale, Default::default()),
            Err(SearchError::MissingBuilds)
        ));
        let mut file = reference(&engine, hit);
        file.build.build = build;
        assert_eq!(
            engine
                .read_file(&scope(&[1, 2]), &file, None, 100)
                .unwrap()
                .status,
            ReadStatus::StalePin
        );
    }
    let mut file = reference(&engine, hit);
    file.path = RepositoryPath::new("missing.rs".into()).unwrap();
    assert_eq!(
        engine
            .read_file(&scope(&[1, 2]), &file, None, 100)
            .unwrap()
            .status,
        ReadStatus::NotFound
    );
    let mut invalid = HydrateTarget {
        file: hit.rank.identity.file,
        range: ByteRange::new(0, 0).unwrap(),
        symbol_ordinal: None,
    };
    invalid.file.repository_id = repo(99);
    assert!(matches!(
        engine.hydrate(
            &valid.scope,
            &valid.builds,
            &[invalid],
            0,
            ExecutionBudget::default(),
            Default::default()
        ),
        Err(SearchError::Invalid(_))
    ));
}

#[test]
fn the_first_invalid_pin_in_request_order_decides_the_error() {
    let engine = small();
    let valid = request(&engine, SearchAst::MatchAll);
    let (one, two) = (valid.builds[0], valid.builds[1]);
    let outside = BuildPin {
        repository_id: repo(99),
        ..one
    };
    let mut stale = one;
    stale.build = identity(1, 99).build;
    let duplicate = |r: &Result<SearchPage, SearchError>| matches!(r, Err(SearchError::Invalid(_)));
    let out_of_scope =
        |r: &Result<SearchPage, SearchError>| matches!(r, Err(SearchError::OutOfScope));
    type Expected<'a> = &'a dyn Fn(&Result<SearchPage, SearchError>) -> bool;
    let cases: [(Vec<BuildPin>, Expected); 5] = [
        (vec![two, one, two, outside], &duplicate),
        (vec![two, outside, one, two], &out_of_scope),
        (vec![outside, one, outside], &out_of_scope),
        (vec![stale, two, one], &duplicate),
        (vec![two, stale], &|r| {
            matches!(r, Err(SearchError::MissingBuilds))
        }),
    ];
    for (builds, expected) in cases {
        let mut request = valid.clone();
        request.builds = builds.clone();
        let result = engine.search(None, request, Default::default());
        assert!(expected(&result), "{builds:?}: {:?}", result.err());
    }
}

#[test]
fn one_build_over_3400_partitions_serves_search_hydrate_tree_and_file() {
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = (0..3401)
        .map(|part| {
            fixture(
                identity(1, 1),
                part,
                3401,
                vec![file(&format!("f{part:04}.rs"), "alpha")],
            )
        })
        .collect();
    install(&engine, &fixtures, 1);
    let input = request(&engine, literal_query("alpha"));
    assert_eq!(input.builds.len(), 1);
    let page = engine
        .search(None, input.clone(), Default::default())
        .unwrap();
    let mut all = input.clone();
    all.options.page_size = MAX_PAGE_SIZE;
    let mut found = 0;
    loop {
        let page = engine
            .search(None, all.clone(), Default::default())
            .unwrap();
        assert!(page.execution.complete());
        found += page.results.len();
        all.after = page.next;
        if all.after.is_none() {
            break;
        }
    }
    assert_eq!(found, 3401);
    let targets: Vec<_> = files(&page).into_iter().map(target).collect();
    let hydrated = engine
        .hydrate(
            &input.scope,
            &input.builds,
            &targets,
            10,
            ExecutionBudget::default(),
            Default::default(),
        )
        .unwrap();
    assert!(hydrated.execution.complete());
    assert!(
        hydrated
            .matches
            .iter()
            .all(|h| h.status == ReadStatus::Found)
    );
    let tree = engine
        .list_tree(
            &ListTreeRequest {
                scope: scope(&[1]),
                build: input.builds[0],
                directory: String::new(),
                page_size: 1000,
                continuation: None,
                budget: ExecutionBudget::default(),
            },
            Default::default(),
        )
        .unwrap();
    assert_eq!(tree.status, ReadStatus::Found);
    assert_eq!(tree.entries.len(), 1000);
    assert!(tree.continuation.is_some());
    for path in ["f0000.rs", "f1700.rs", "f3400.rs"] {
        let read = engine
            .read_file(&scope(&[1]), &path_reference(&engine, 1, path), None, 100)
            .unwrap();
        assert_eq!(read.content, b"alpha", "{path}");
    }
    assert_eq!(
        engine
            .read_file(
                &scope(&[1]),
                &path_reference(&engine, 1, "f3401.rs"),
                None,
                100
            )
            .unwrap()
            .status,
        ReadStatus::NotFound
    );
}

#[test]
fn ten_thousand_repository_builds_execute_without_partition_pin_limit() {
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = (1..=10_000)
        .map(|r| fixture(identity(r, r as u128), 0, 1, vec![]))
        .collect();
    install(&engine, &fixtures, 1);
    engine.registry().compact(tenant()).unwrap();
    let mut request = SearchRequest::new(
        scope(&(1..=10_000).collect::<Vec<_>>()),
        SearchAst::MatchAll,
    );
    request.builds = fixtures
        .iter()
        .map(|f| BuildPin::from(f.reference.content()))
        .collect();
    let page = engine.search(None, request, Default::default()).unwrap();
    assert_eq!(page.execution.artifacts_examined, 10_000);
    assert!(page.execution.complete());
    assert_eq!(matched(&page), 0);
}

#[test]
fn two_builds_of_one_repository_serve_each_pin_its_own_content() {
    let engine = SearchEngine::new();
    let (old, new, other) = (identity(1, 1), identity(1, 2), identity(2, 3));
    install(
        &engine,
        &[
            fixture(old.clone(), 0, 2, vec![file("src/a.rs", "old alpha\n")]),
            fixture(
                old.clone(),
                1,
                2,
                vec![declarations(
                    "src/b.rs",
                    &[("OldName", SymbolType::Function)],
                )],
            ),
            fixture(
                new.clone(),
                0,
                1,
                vec![
                    file("src/a.rs", "new alpha\n"),
                    declarations("src/c.rs", &[("NewName", SymbolType::Function)]),
                ],
            ),
            fixture(other.clone(), 0, 1, vec![file("lib.rs", "alpha\n")]),
        ],
        1,
    );
    let (old, new, other) = (
        BuildPin::from(&old),
        BuildPin::from(&new),
        BuildPin::from(&other),
    );
    assert_eq!(
        engine
            .registry()
            .snapshot(tenant())
            .active()
            .map(|(build, _)| build)
            .copied()
            .collect::<Vec<_>>(),
        vec![old, new, other]
    );
    for (pin, paths, content, name, absent) in [
        (
            old,
            ["src/a.rs", "src/b.rs"],
            "old alpha\n",
            "OldName",
            "NewName",
        ),
        (
            new,
            ["src/a.rs", "src/c.rs"],
            "new alpha\n",
            "NewName",
            "OldName",
        ),
    ] {
        let mut input = SearchRequest::new(scope(&[1, 2]), literal_query("alpha"));
        input.builds = vec![pin, other];
        let page = engine
            .search(None, input.clone(), Default::default())
            .unwrap();
        let mut hits: Vec<_> = files(&page)
            .into_iter()
            .map(|h| (h.file.build, h.file.path.as_str().to_owned()))
            .collect();
        hits.sort();
        assert_eq!(
            hits,
            vec![
                (pin, paths[0].to_owned()),
                (pin, paths[1].to_owned()),
                (other, "lib.rs".to_owned())
            ]
        );
        let targets: Vec<_> = files(&page).into_iter().map(target).collect();
        let hydrated = engine
            .hydrate(
                &input.scope,
                &input.builds,
                &targets,
                10,
                ExecutionBudget::default(),
                Default::default(),
            )
            .unwrap();
        assert!(
            hydrated
                .matches
                .iter()
                .all(|h| h.status == ReadStatus::Found)
        );
        let reference = |path: &str| FileReference {
            build: pin,
            path: RepositoryPath::new(path.into()).unwrap(),
        };
        let read = engine
            .read_file(&scope(&[1]), &reference("src/a.rs"), None, 100)
            .unwrap();
        assert_eq!(read.content, content.as_bytes());
        let tree = engine
            .list_tree(
                &ListTreeRequest {
                    scope: scope(&[1]),
                    build: pin,
                    directory: "src".into(),
                    page_size: 10,
                    continuation: None,
                    budget: ExecutionBudget::default(),
                },
                Default::default(),
            )
            .unwrap();
        assert_eq!(
            tree.entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            paths
        );
        let symbols = engine
            .list_symbols(
                &scope(&[1]),
                &reference(paths[1]),
                10,
                None,
                ExecutionBudget::default(),
                Default::default(),
            )
            .unwrap();
        assert_eq!(
            symbols
                .symbols
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec![name]
        );
        for (text, count) in [(name, 1), (absent, 0)] {
            let lookup = SymbolLookupRequest {
                scope: input.scope.clone(),
                builds: input.builds.clone(),
                name: PreparedQuery::new(SearchAst::Filter(FilterAst::SymbolName(
                    SymbolNameMatcher::Equals {
                        text: text.into(),
                        case_mode: CaseMode::Yes,
                    },
                )))
                .unwrap(),
                kind: None,
                path: None,
                language: None,
                page_size: 10,
                max_file_bytes: SearchOptions::default().max_file_bytes,
                budget: ExecutionBudget::default(),
                after: None,
            };
            let page = engine.lookup_symbols(lookup, Default::default()).unwrap();
            assert_eq!(page.totals.declarations, count, "{text}");
        }
    }
}
