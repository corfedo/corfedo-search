mod common;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
use std::collections::BTreeSet;
#[test]
fn explicit_build_preserves_full_partition_traversal() {
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = [
        "ffffffff-ffff-4fff-8fff-ffffffffffff",
        "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
    ]
    .iter()
    .enumerate()
    .map(|(part, id)| {
        fixture_with_id(
            identity(1, 1),
            part as u32,
            3,
            (0..7)
                .map(|i| file(&format!("src/p{part}_{i}.rs"), "alpha\n"))
                .collect(),
            id.parse().unwrap(),
        )
    })
    .collect();
    install(&engine, &fixtures, 1);
    let mut query = request(&engine, literal_query("alpha"));
    query.options.page_size = 2;
    let mut found = BTreeSet::new();
    loop {
        let page = engine
            .search(None, query.clone(), Cancellation::default())
            .unwrap();
        assert!(page.execution.complete());
        for hit in files(&page) {
            assert!(found.insert(rank(hit)));
        }
        if page.next.is_none() {
            break;
        }
        query.after = page.next;
        query.builds.reverse();
        query.options.page_size = if query.options.page_size == 2 { 3 } else { 2 };
    }
    assert_eq!(found.len(), 21);
}

#[test]
fn complete_file_and_symbol_traversal_beyond_4096_across_partitions() {
    for symbolic in [false, true] {
        let e = SearchEngine::new();
        let mut fixtures = vec![];
        for partition in 0..4 {
            let files = (0..1250)
                .map(|i| {
                    let n = partition * 1250 + i;
                    if symbolic {
                        declarations(
                            &format!("src/f{n:05}.rs"),
                            &[
                                ("Alpha", SymbolType::Function),
                                ("Beta", SymbolType::Method),
                            ],
                        )
                    } else {
                        file(&format!("src/f{n:05}.rs"), "alpha\n")
                    }
                })
                .collect();
            fixtures.push(fixture(identity(1, 1), partition, 4, files));
        }
        install(&e, &fixtures, 1);
        let query = if symbolic {
            SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Function))
        } else {
            literal_query("alpha")
        };
        let mut q = request(&e, query);
        q.options.page_size = 97;
        q.options.snippet_bytes = 0;
        let mut identities = BTreeSet::new();
        let mut previous = None;
        let mut pages = 0;
        loop {
            let p = e.search(None, q.clone(), Cancellation::default()).unwrap();
            assert!(p.execution.complete());
            assert!(p.execution.retained_results <= q.options.page_size);
            for h in &files(&p) {
                assert!(identities.insert(rank(h)));
                if let Some(prior) = &previous {
                    assert!(*prior < rank(h));
                }
                previous = Some(rank(h));
            }
            pages += 1;
            if p.next.is_none() {
                break;
            }
            q.after = p.next;
            q.options.page_size = if pages % 2 == 0 { 113 } else { 61 };
        }
        assert_eq!(identities.len(), 5000);
        assert!(pages > 40);
    }
}

#[test]
fn exact_full_final_page_has_no_continuation() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            (0..20)
                .map(|i| file(&format!("src/f{i:02}.rs"), "alpha\n"))
                .collect(),
        )],
        1,
    );
    let mut q = request(&e, literal_query("alpha"));
    q.options.page_size = 10;
    let p = e.search(None, q.clone(), Cancellation::default()).unwrap();
    assert!(p.next.is_some());
    q.after = p.next;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    assert_eq!(files(&p).len(), 10);
    assert!(p.next.is_none());
}

#[test]
fn search_after_is_independent_of_current_scope_query_and_loaded_pins() {
    let e = small();
    let mut q = request(&e, literal_query("alpha"));
    q.options.page_size = 1;
    let page = e.search(None, q.clone(), Cancellation::default()).unwrap();
    q.after = Some(SearchPosition::FileMatch(rank(files(&page)[0])));
    let mut changed = q.clone();
    changed.query = literal_query("missing").into();
    assert!(
        e.search(None, changed, Cancellation::default())
            .unwrap()
            .results
            .is_empty()
    );
    // The key lies in repository 1: repository 2's match ranks after it.
    let mut changed = q.clone();
    changed.scope = scope(&[2]);
    changed.builds.retain(|b| b.repository_id == repo(2));
    changed.options.page_size = MAX_PAGE_SIZE;
    let page = e.search(None, changed, Cancellation::default()).unwrap();
    assert!(page.next.is_none());
    assert_eq!(paths(&page), BTreeSet::from(["pkg/handler.go".to_owned()]));
    // Files larger than the limit are skipped by policy and match nothing.
    let mut changed = q.clone();
    changed.options.max_file_bytes = 1;
    let page = e.search(None, changed, Cancellation::default()).unwrap();
    assert!(page.results.is_empty() && page.next.is_none());
    assert!(
        page.execution
            .partial_reasons
            .contains(&PartialReason::FilePolicySkip)
    );
    e.registry()
        .set_desired(tenant(), PlacementSnapshotRevision::new(2).unwrap(), vec![])
        .unwrap();
    assert!(matches!(
        e.search(None, q, Cancellation::default()),
        Err(SearchError::MissingBuilds)
    ));
}

/// Repository 1 in one shard, repository 2 in two partitions, repository 3 in one shard.
fn positions() -> (SearchEngine, Vec<Fixture>) {
    let e = SearchEngine::new();
    let fixtures = vec![
        fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("src/a.rs", "needle"),
                file("src/b.rs", "needle"),
                file("tests/t.rs", "needle"),
            ],
        ),
        fixture(
            identity(2, 2),
            0,
            2,
            vec![file("src/c.rs", "needle"), file("src/d.rs", "other")],
        ),
        fixture(
            identity(2, 2),
            1,
            2,
            vec![file("src/e.rs", "needle"), file("vendor/v.rs", "needle")],
        ),
        fixture(identity(3, 3), 0, 1, vec![file("src/f.rs", "needle")]),
    ];
    install(&e, &fixtures, 1);
    (e, fixtures)
}

#[test]
fn stale_and_foreign_positions_continue_with_the_matches_in_scope_after_them() {
    let (e, fixtures) = positions();
    let search = |query: SearchAst, ids: &[u64], after: &RankKey| {
        let mut q = SearchRequest::new(scope(ids), query.clone());
        q.builds = builds(&e)
            .into_iter()
            .filter(|b| ids.contains(&b.repository_id.get()))
            .collect();
        q.options.page_size = MAX_PAGE_SIZE;
        q.after = Some(SearchPosition::FileMatch(after.clone()));
        let page = e.search(None, q, Cancellation::default()).unwrap();
        assert!(page.execution.complete() && page.next.is_none());
        // The reference order of the scope's results, those ranked after the position.
        let shards: Vec<&Fixture> = fixtures
            .iter()
            .filter(|f| ids.contains(&f.reference.content().repository_id.get()))
            .collect();
        let query = PreparedQuery::new(query).unwrap();
        let request = reference::Request {
            query: &query,
            shards: shards.iter().map(|f| &*f.reader).collect(),
            result_type: ResultType::FileMatch,
            max_file_bytes: SearchOptions::default().max_file_bytes,
            modules: vec![],
        };
        let position = order::ranked(order::FILE_MATCH, after);
        let expected: Vec<FilePosition> = reference::search(&request)
            .hits()
            .iter()
            .filter(|h| h.key > position)
            .map(|h| h.position)
            .collect();
        let found: Vec<FilePosition> = files(&page)
            .into_iter()
            .map(|h| h.rank.identity.file)
            .collect();
        assert_eq!(found, expected, "{ids:?} {after:?}");
        found.len()
    };
    let needle = || literal_query("needle");
    let all = run(&e, needle());
    let key = |path: &str| {
        rank(
            files(&all)
                .into_iter()
                .find(|h| h.file.path.as_str() == path)
                .unwrap(),
        )
    };
    let at = |base: &RankKey, repository, partition, file_ordinal| {
        RankKey::new(
            base.relevance,
            base.module_rank,
            HitIdentity {
                file: FilePosition {
                    repository_id: repo(repository),
                    partition,
                    file_ordinal,
                },
            },
        )
    };
    // A key in a repository outside the scope, before and between the repositories in scope.
    assert!(search(needle(), &[2, 3], &key("src/b.rs")) > 0);
    assert!(search(needle(), &[1, 3], &key("src/c.rs")) > 0);
    // A key in a partition the current build does not have.
    let c = key("src/c.rs");
    assert!(search(needle(), &[1, 2, 3], &at(&c, 2, 5, 0)) > 0);
    // A key at a file that does not match the query, and one past the shard's last file.
    let other = SearchRequest {
        builds: builds(&e),
        ..SearchRequest::new(scope(&[1, 2, 3]), literal_query("other"))
    };
    let page = e.search(None, other, Cancellation::default()).unwrap();
    let stale = rank(files(&page)[0]);
    assert_eq!(stale.identity.file, at(&c, 2, 0, 1).identity.file);
    search(needle(), &[1, 2, 3], &stale);
    search(needle(), &[1, 2, 3], &at(&key("src/a.rs"), 1, 0, 100));
    // Keys before every result and after every result.
    let first = rank(files(&all)[0]);
    assert_eq!(
        search(needle(), &[1, 2, 3], &at(&first, 1, 0, 0)),
        files(&all).len() - 1
    );
    let last = rank(files(&all).last().unwrap());
    assert_eq!(search(needle(), &[1, 2, 3], &last), 0);
}

#[test]
fn malformed_search_after_is_rejected_even_on_empty_scope() {
    let e = small();
    let page = e
        .search(
            None,
            request(&e, SearchAst::MatchAll),
            Cancellation::default(),
        )
        .unwrap();
    let rank = rank(files(&page)[0]);
    let mut q = request(&e, SearchAst::MatchAll);
    q.scope = scope(&[]);
    // A position of another projection, and a repository position with a relevance.
    for (result_type, after) in [
        (ResultType::FileMatch, SearchPosition::FileName(rank)),
        (
            ResultType::Repository,
            SearchPosition::Repository(RepositoryRank {
                relevance: 1,
                identity: repo(1),
            }),
        ),
    ] {
        q.options.result_type = result_type;
        q.after = Some(after);
        assert!(matches!(
            e.search(None, q.clone(), Cancellation::default()),
            Err(SearchError::Invalid(_))
        ));
    }
}
