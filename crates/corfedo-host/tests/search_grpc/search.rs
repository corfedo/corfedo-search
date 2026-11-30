use crate::node::*;
use crate::support::{self, *};
use corfedo_protocol::engine as p;
use std::time::{Duration, Instant};

fn text(text: &str) -> p::SearchAst {
    p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode { text: text.into() })),
    }
}

/// The paths of a search page's file results, in order.
fn paths(response: p::SearchResponse) -> Vec<String> {
    let Some(p::search_response::Result::Page(page)) = response.result else {
        panic!("search page: {response:?}")
    };
    assert!(page.next.is_empty(), "{page:?}");
    page.results
        .into_iter()
        .map(|result| match result.result {
            Some(p::search_result::Result::File(file)) => file.file.unwrap().path,
            other => panic!("file result: {other:?}"),
        })
        .collect()
}

/// A search over gRPC ranks modules with the tenant's module index in service: of two files with
/// the same evidence, the one in the module the index ranks for the query's module text ranks
/// first, while without an index the file position decides. The tally of a query with a text
/// node counts the files its search returns.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_ranks_the_files_of_the_modules_the_tenants_module_index_ranks() {
    let root = tempfile::tempdir().unwrap();
    let same = "fn run() { session(); token(); }\n";
    let output = build_repository(
        root.path(),
        41,
        42,
        &[
            ("src/alpha/x.rs", same),
            ("src/zeta/x.rs", same),
            ("src/zeta/session_token.rs", "pub fn session_token() {}\n"),
        ],
        1024 * 1024,
    );
    let (node, client, pins, shutdown) =
        serving_node(root.path(), node_config(root.path()), &[output]).await;
    let index = indexed(&node, &pins).await;
    let mut request = search();
    request.query = Some(text("session token"));
    let response = client
        .clone()
        .search(support::request(request.clone(), Duration::from_secs(10)))
        .await
        .unwrap()
        .into_inner();
    let ranked = paths(response.clone());
    assert_eq!(ranked.len(), 3, "{ranked:?}");
    assert!(ranked[0].starts_with("src/zeta/"), "{ranked:?}");
    let position = |path: &str| ranked.iter().position(|p| p == path).unwrap();
    assert!(
        position("src/zeta/x.rs") < position("src/alpha/x.rs"),
        "{ranked:?}"
    );
    // The node's page is the engine's with the index in service, and without an index the two
    // files of the same evidence are in position order.
    let engine = |modules| {
        let input = corfedo_search::SearchRequest::try_from(&request).unwrap();
        let page = node
            .search()
            .search_until(
                modules,
                input,
                corfedo_search::Cancellation::default(),
                Instant::now() + Duration::from_secs(60),
            )
            .unwrap();
        corfedo_protocol::serving::search_response(&page, corfedo_search::ResultType::FileMatch)
    };
    let orders = |response: &p::SearchResponse| match &response.result {
        Some(p::search_response::Result::Page(page)) => page
            .results
            .iter()
            .map(|r| match &r.result {
                Some(p::search_result::Result::File(f)) => (f.file.clone(), f.order.clone()),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(orders(&engine(Some(index.snapshot()))), orders(&response));
    let unranked = paths(engine(None));
    assert!(
        unranked.iter().position(|p| p == "src/alpha/x.rs")
            < unranked.iter().position(|p| p == "src/zeta/x.rs"),
        "{unranked:?}"
    );
    drop(index);
    // A text node with other nodes, and file-name results of a text node.
    request.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
            children: vec![
                text("session"),
                p::SearchAst {
                    node: Some(p::search_ast::Node::NotNode(Box::new(p::NotNode {
                        inner: Some(Box::new(p::SearchAst {
                            node: Some(p::search_ast::Node::Filter(p::FilterNode {
                                kind: Some(p::filter_node::Kind::PathContains("alpha".into())),
                            })),
                        })),
                    }))),
                },
            ],
        })),
    });
    request.options.as_mut().unwrap().result_type = Some(p::SearchResultType::FileName as i32);
    let names = paths(
        client
            .clone()
            .search(support::request(request.clone(), Duration::from_secs(10)))
            .await
            .unwrap()
            .into_inner(),
    );
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names.iter().all(|p| p.starts_with("src/zeta/")),
        "{names:?}"
    );
    // The tally of each query is the engine's and counts the files its file-match search
    // returns over gRPC.
    for query in [text("session token"), request.query.clone().unwrap()] {
        let mut search = request.clone();
        search.query = Some(query.clone());
        search.options.as_mut().unwrap().result_type = Some(p::SearchResultType::FileMatch as i32);
        let hits = paths(
            client
                .clone()
                .search(support::request(search, Duration::from_secs(10)))
                .await
                .unwrap()
                .into_inner(),
        );
        assert!(!hits.is_empty());
        let mut tally = tally_request();
        tally.query = Some(query);
        let response = client
            .clone()
            .tally(support::request(tally.clone(), Duration::from_secs(10)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(untimed(response.clone()), engine_tally(&node, &tally));
        let Some(p::tally_response::Result::Step(step)) = response.result else {
            panic!("tally step: {response:?}")
        };
        assert!(step.next.is_empty(), "{step:?}");
        assert_eq!(step.files, hits.len() as u64, "{hits:?}");
        assert_eq!(
            step.repositories,
            [p::RepositoryTally {
                repository_id: 42,
                files: step.files
            }]
        );
    }
    shutdown.await;
}

/// A search page's results, `next` and partial reasons, without its work and timing.
fn outcome(response: &p::SearchResponse) -> (Vec<p::SearchResult>, Vec<u8>, Vec<i32>) {
    let Some(p::search_response::Result::Page(page)) = &response.result else {
        panic!("search page: {response:?}")
    };
    let execution = page.execution.as_ref().unwrap();
    (
        page.results.clone(),
        page.next.clone(),
        execution.partial_reasons.clone(),
    )
}

/// About 2.6 MB of candidates of `needle` AND the phrase `needle();` in shards of at most
/// 300 KB, a quarter of them rejected by their checks: once a page of 100 has its first hit, the
/// checks of the following candidates run ahead over a pool that fans out. Over gRPC, on the
/// node's pool whatever its size, such a search and one of five places followed through `next`
/// are the engine's searches without workers.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_on_a_node_that_fans_out_is_the_search_without_workers() {
    let root = tempfile::tempdir().unwrap();
    let sources: Vec<(String, String)> = (0..40)
        .map(|i| {
            let tail = if i % 4 == 3 { "needle;" } else { "needle();" };
            (
                format!("src/f{i:02}.rs"),
                format!("{}fn f() {{ {tail} }}\n", "let x = 1;\n".repeat(6_000)),
            )
        })
        .collect();
    let files: Vec<(&str, &str)> = sources
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let output = build_repository(root.path(), 41, 42, &files, 300_000);
    let (node, client, _, shutdown) =
        serving_node(root.path(), node_config(root.path()), &[output]).await;
    let mut request = search();
    request.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
            children: vec![
                text("needle"),
                p::SearchAst {
                    node: Some(p::search_ast::Node::Literal(p::LiteralNode {
                        text: "needle();".into(),
                        field: None,
                        case_mode: p::CaseMode::Auto as i32,
                    })),
                },
            ],
        })),
    });
    let engine = |request: &p::SearchRequest, workers| {
        let input = corfedo_search::SearchRequest::try_from(request).unwrap();
        let page = node
            .search()
            .search_with_workers(
                None,
                input,
                corfedo_search::Cancellation::default(),
                Instant::now() + Duration::from_secs(60),
                workers,
            )
            .unwrap();
        corfedo_protocol::serving::search_response(&page, corfedo_search::ResultType::FileMatch)
    };
    // The fixture fans out: an idle pool of four threads per query with the default bytes per
    // thread grants a worker to the search, whose page is the one without workers.
    let granted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = granted.clone();
    let pool = corfedo_search::WorkerPool::new(
        corfedo_search::WorkerLimits {
            threads: 3,
            query_threads: 4,
            tenant_workers: 3,
            bytes_per_thread: corfedo_search::WorkerLimits::DEFAULT_BYTES_PER_THREAD,
        },
        Box::new(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Some(Box::new(()) as Box<dyn Send>)
        }),
    )
    .unwrap();
    let alone = engine(&request, None);
    assert_eq!(outcome(&engine(&request, Some(&pool))), outcome(&alone));
    assert!(granted.load(std::sync::atomic::Ordering::Acquire) > 0);
    let (results, next, reasons) = outcome(&alone);
    assert_eq!((results.len(), next.is_empty()), (30, true));
    assert!(reasons.is_empty(), "{reasons:?}");
    let grpc = |request: p::SearchRequest| {
        let client = client.clone();
        async move {
            client
                .clone()
                .search(support::request(request, Duration::from_secs(10)))
                .await
                .unwrap()
                .into_inner()
        }
    };
    assert_eq!(outcome(&grpc(request.clone()).await), outcome(&alone));
    // Pages of five followed through `next` over gRPC are the engine's pages without workers
    // and join to the page of 100.
    request.options.as_mut().unwrap().page_size = 5;
    let mut joined = vec![];
    loop {
        let page = outcome(&grpc(request.clone()).await);
        assert_eq!(
            page,
            outcome(&engine(&request, None)),
            "after {:?}",
            request.after
        );
        joined.extend(page.0);
        if page.1.is_empty() {
            break;
        }
        request.after = page.1;
    }
    assert_eq!(joined, results);
    shutdown.await;
}
