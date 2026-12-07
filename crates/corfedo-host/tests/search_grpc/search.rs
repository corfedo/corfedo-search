use crate::node::*;
use crate::support::{self, *};
use corfedo_protocol::engine as p;
use std::time::{Duration, Instant};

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
        corfedo_protocol::serving::search_response(
            &page,
            corfedo_search::ResultType::FileMatch,
            p::ModuleRankingSource::Node,
        )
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
    assert_eq!(orders(&engine(Some(&index))), orders(&response));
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
        corfedo_protocol::serving::search_response(
            &page,
            corfedo_search::ResultType::FileMatch,
            p::ModuleRankingSource::Node,
        )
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

/// The module rank in a file result's order key; 100 for none.
fn module_rank(order: &[u8]) -> u32 {
    u32::from_be_bytes(order[9..13].try_into().unwrap())
}

/// A search page's file paths with their module ranks, and the ranking the page states.
fn ranked_paths(response: &p::SearchResponse) -> (Vec<(String, u32)>, i32) {
    let Some(p::search_response::Result::Page(page)) = &response.result else {
        panic!("search page: {response:?}")
    };
    let files = (page.results.iter())
        .map(|result| match &result.result {
            Some(p::search_result::Result::File(file)) => (
                file.file.as_ref().unwrap().path.clone(),
                module_rank(&file.order),
            ),
            other => panic!("file result: {other:?}"),
        })
        .collect();
    (files, page.module_ranking)
}

/// The module ranking rounds over gRPC on one node: its statistics part, its candidates scored
/// with that part in order key order, and a search with their cut as the supplied ranking, which
/// returns the page of the node's own ranking and states which ranking it used. Supplied ranks
/// with gaps are the files' module ranks; an empty supplied ranking ranks no module. A query
/// without a module text, which the node does not rank, takes a supplied ranking's ranks.
#[tokio::test(flavor = "multi_thread")]
async fn module_ranking_rounds_supply_the_ranking_a_search_uses() {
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
    let _index = indexed(&node, &pins).await;
    let mut request = search();
    request.query = Some(text("session token"));
    let statistics = client
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::module_statistics_response::Result::Statistics(result)) = statistics.result else {
        panic!("statistics: {statistics:?}")
    };
    assert!(result.execution.unwrap().compute_us > 0);
    let part = result.statistics.unwrap();
    assert_eq!(part.revision, corfedo_protocol::MODULE_RANKING_REVISION);
    assert_eq!(part.terms_digest.len(), 32);
    assert!(part.modules > 0, "{part:?}");
    assert_eq!(part.document_frequencies.len(), 2 * 4, "{part:?}");
    let candidates = client
        .clone()
        .rank_modules(support::request(
            rank_request(&request, vec![part]),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::rank_modules_response::Result::Candidates(candidates)) = candidates.result else {
        panic!("candidates: {candidates:?}")
    };
    let modules: Vec<corfedo_discovery::RankedModule> = (candidates.modules.iter())
        .map(|m| corfedo_search::order::parse_module(&m.order).unwrap())
        .collect();
    assert!(!modules.is_empty());
    assert!(
        (candidates.modules.windows(2)).all(|w| w[0].order < w[1].order),
        "{modules:?}"
    );
    assert_eq!(modules[0].key.directory, "src/zeta", "{modules:?}");
    let search_with = |ranking: Option<Vec<p::ModuleRank>>| {
        let mut request = request.clone();
        request.module_ranking = ranking.map(|modules| p::ModuleRanking { modules });
        let client = client.clone();
        async move {
            client
                .clone()
                .search(support::request(request, Duration::from_secs(10)))
                .await
        }
    };
    // The candidates as a cut whose first module has rank `first` and each next one `step` more.
    let cut = |first: u32, step: u32| -> Vec<p::ModuleRank> {
        (modules.iter().enumerate())
            .map(|(rank, m)| p::ModuleRank {
                repository_id: m.key.repository_id.get(),
                directory: m.key.directory.clone(),
                rank: first + rank as u32 * step,
            })
            .collect()
    };
    // The cut of one node's list has the ranks of its list.
    let own = search_with(None).await.unwrap().into_inner();
    let supplied = search_with(Some(cut(0, 1))).await.unwrap().into_inner();
    assert_eq!(outcome(&supplied), outcome(&own));
    let (files, ranking) = ranked_paths(&own);
    assert_eq!(ranking, p::ModuleRankingSource::Node as i32);
    assert_eq!(
        files[0],
        ("src/zeta/session_token.rs".into(), 0),
        "{files:?}"
    );
    assert_eq!(
        ranked_paths(&supplied).1,
        p::ModuleRankingSource::Supplied as i32
    );
    // Ranks with gaps, as a group's share of a cut across nodes has them.
    let gaps = search_with(Some(cut(3, 2))).await.unwrap().into_inner();
    let (files, ranking) = ranked_paths(&gaps);
    assert_eq!(ranking, p::ModuleRankingSource::Supplied as i32);
    for (path, rank) in &files {
        let expected = match path.rsplit_once('/').unwrap().0 {
            "src/zeta" => 3,
            "src/alpha" if modules.len() > 1 => 5,
            _ => 100,
        };
        assert_eq!(*rank, expected, "{files:?} {modules:?}");
    }
    // An empty ranking gives no file a module rank, so the file position decides.
    let unranked = search_with(Some(vec![])).await.unwrap().into_inner();
    let (files, ranking) = ranked_paths(&unranked);
    assert_eq!(ranking, p::ModuleRankingSource::Supplied as i32);
    assert!(files.iter().all(|(_, rank)| *rank == 100), "{files:?}");
    let position = |path: &str| files.iter().position(|(p, _)| p == path);
    assert!(
        position("src/alpha/x.rs") < position("src/zeta/x.rs"),
        "{files:?}"
    );
    // A query without a module text takes a supplied ranking too: a match-all query, which the
    // node does not rank itself.
    let mut all = request.clone();
    all.query = search().query;
    let zeta = vec![p::ModuleRank {
        repository_id: 42,
        directory: "src/zeta".into(),
        rank: 3,
    }];
    for (ranking, source) in [
        (None, p::ModuleRankingSource::Node),
        (Some(zeta), p::ModuleRankingSource::Supplied),
    ] {
        all.module_ranking = ranking.clone().map(|modules| p::ModuleRanking { modules });
        let response = client
            .clone()
            .search(support::request(all.clone(), Duration::from_secs(10)))
            .await
            .unwrap()
            .into_inner();
        let (files, stated) = ranked_paths(&response);
        assert_eq!(stated, source as i32);
        assert_eq!(files.len(), 3, "{files:?}");
        for (path, rank) in &files {
            let expected = match ranking {
                Some(_) if path.starts_with("src/zeta/") => 3,
                _ => 100,
            };
            assert_eq!(*rank, expected, "{files:?}");
        }
    }
    // A repository projection states the ranking too.
    let mut repositories = request.clone();
    repositories.options.as_mut().unwrap().result_type =
        Some(p::SearchResultType::Repository as i32);
    for (ranking, source) in [
        (None, p::ModuleRankingSource::Node),
        (
            Some(p::ModuleRanking::default()),
            p::ModuleRankingSource::Supplied,
        ),
    ] {
        repositories.module_ranking = ranking;
        let response = client
            .clone()
            .search(support::request(
                repositories.clone(),
                Duration::from_secs(10),
            ))
            .await
            .unwrap()
            .into_inner();
        let Some(p::search_response::Result::Page(page)) = response.result else {
            panic!("{response:?}")
        };
        assert_eq!(page.results.len(), 1);
        assert_eq!(page.module_ranking, source as i32);
    }
    shutdown.await;
}

/// A supplied ranking the engine rejects is an invalid request, like other invalid searches:
/// more than 100 modules, a rank of 100, ranks that do not ascend strictly, a module twice, a
/// module of a repository the request does not pin, and an invalid repository ID.
#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_supplied_ranking_is_an_invalid_search() {
    let root = tempfile::tempdir().unwrap();
    let output = build_repository(
        root.path(),
        41,
        42,
        &[("src/zeta/x.rs", "fn run() { session(); token(); }\n")],
        1024 * 1024,
    );
    let (_node, client, _, shutdown) =
        serving_node(root.path(), node_config(root.path()), &[output]).await;
    let module = |repository_id: u64, directory: &str, rank: u32| p::ModuleRank {
        repository_id,
        directory: directory.into(),
        rank,
    };
    let mut request = search();
    request.query = Some(text("session token"));
    let rankings = [
        (0..101).map(|r| module(42, &format!("m{r}"), r)).collect(),
        vec![module(42, "src/zeta", 100)],
        vec![module(42, "src/zeta", 5), module(42, "src", 3)],
        vec![module(42, "src/zeta", 3), module(42, "src", 3)],
        vec![module(42, "src/zeta", 0), module(42, "src/zeta", 1)],
        vec![module(42, "src/zeta", 0), module(7, "src", 1)],
        vec![module(0, "src/zeta", 0)],
    ];
    for modules in rankings {
        request.module_ranking = Some(p::ModuleRanking {
            modules: modules.clone(),
        });
        let status = client
            .clone()
            .search(support::request(request.clone(), Duration::from_secs(10)))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{modules:?}");
    }
    // The same search without a module text takes the same checks.
    request.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::MatchAll(p::MatchAllNode {})),
    });
    request.module_ranking = Some(p::ModuleRanking {
        modules: vec![module(42, "src/zeta", 3), module(42, "src", 3)],
    });
    let status = client
        .clone()
        .search(support::request(request, Duration::from_secs(10)))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    shutdown.await;
}

/// The rounds answer as Search does: `missing_builds` for a pinned build the node does not hold,
/// `invalid_query` for a query the engine does not run, and `no_progress`, never a partial part
/// or list, when the budget stops them, at the query's preparation or inside the round; a part
/// of another query or with an invalid name match is an invalid request before any work.
#[tokio::test(flavor = "multi_thread")]
async fn module_ranking_rounds_answer_missing_builds_invalid_queries_and_stops() {
    let root = tempfile::tempdir().unwrap();
    let output = build_repository(
        root.path(),
        41,
        42,
        &[
            ("src/zeta/x.rs", "fn run() { session(); token(); }\n"),
            ("src/zeta/session_token.rs", "pub fn session_token() {}\n"),
        ],
        1024 * 1024,
    );
    let (node, client, pins, shutdown) =
        serving_node(root.path(), node_config(root.path()), &[output]).await;
    let _index = indexed(&node, &pins).await;
    let mut request = search();
    request.query = Some(text("session token"));
    let rounds = |request: p::SearchRequest, parts: Vec<p::ModuleStatisticsPart>| {
        let client = client.clone();
        async move {
            let search = client
                .clone()
                .search(support::request(request.clone(), Duration::from_secs(10)))
                .await
                .unwrap()
                .into_inner();
            let statistics = client
                .clone()
                .module_statistics(support::request(
                    statistics_request(&request),
                    Duration::from_secs(10),
                ))
                .await
                .unwrap()
                .into_inner();
            let rank = client
                .clone()
                .rank_modules(support::request(
                    rank_request(&request, parts),
                    Duration::from_secs(10),
                ))
                .await
                .unwrap()
                .into_inner();
            (search.result, statistics.result, rank.result)
        }
    };
    let statistics = client
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::module_statistics_response::Result::Statistics(result)) = statistics.result else {
        panic!("statistics: {statistics:?}")
    };
    let part = result.statistics.unwrap();
    // Another build of the pinned repository, which the node does not hold.
    let mut unloaded = request.clone();
    let other = corfedo_model::BuildPin::from(&support::content(43, &"a".repeat(40)));
    unloaded.builds = Some(std::slice::from_ref(&other).into());
    let (search, statistics, rank) = rounds(unloaded, vec![part.clone()]).await;
    assert!(
        matches!(search, Some(p::search_response::Result::MissingBuilds(_))),
        "{search:?}"
    );
    assert!(
        matches!(
            statistics,
            Some(p::module_statistics_response::Result::MissingBuilds(_))
        ),
        "{statistics:?}"
    );
    assert!(
        matches!(
            rank,
            Some(p::rank_modules_response::Result::MissingBuilds(_))
        ),
        "{rank:?}"
    );
    // A query without terms.
    let mut invalid = request.clone();
    invalid.query = Some(text("a"));
    let reason = Some(p::InvalidQuery {
        reason: p::QueryError::NoTerms as i32,
    });
    let (search, statistics, rank) = rounds(invalid, vec![]).await;
    assert_eq!(search, reason.map(p::search_response::Result::InvalidQuery));
    assert_eq!(
        statistics,
        reason.map(p::module_statistics_response::Result::InvalidQuery)
    );
    assert_eq!(
        rank,
        reason.map(p::rank_modules_response::Result::InvalidQuery)
    );
    // A budget of one unit stops every round before it answers, at the query's preparation.
    let mut stopped = request.clone();
    stopped.budget.as_mut().unwrap().max_work_units = 1;
    let (search, statistics, rank) = rounds(stopped, vec![part.clone()]).await;
    let work_limit = p::PartialReason::WorkLimit as i32;
    assert!(
        matches!(&search, Some(p::search_response::Result::NoProgress(stop)) if stop.reason == work_limit),
        "{search:?}"
    );
    assert!(
        matches!(&statistics, Some(p::module_statistics_response::Result::NoProgress(stop)) if stop.reason == work_limit),
        "{statistics:?}"
    );
    assert!(
        matches!(&rank, Some(p::rank_modules_response::Result::NoProgress(stop)) if stop.reason == work_limit),
        "{rank:?}"
    );
    // A budget of one unit less than a round spends stops it inside the round, after it read
    // the module index.
    let mut budget = request.clone();
    let response = client
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::module_statistics_response::Result::Statistics(result)) = response.result else {
        panic!("statistics: {response:?}")
    };
    let work = result.execution.unwrap().work_units;
    budget.budget.as_mut().unwrap().max_work_units = work - 1;
    let response = client
        .clone()
        .module_statistics(support::request(
            statistics_request(&budget),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(
        matches!(&response.result, Some(p::module_statistics_response::Result::NoProgress(stop)) if stop.reason == work_limit),
        "{work}: {response:?}"
    );
    let response = client
        .clone()
        .rank_modules(support::request(
            rank_request(&request, vec![part.clone()]),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::rank_modules_response::Result::Candidates(candidates)) = response.result else {
        panic!("candidates: {response:?}")
    };
    assert!(!candidates.modules.is_empty());
    let work = candidates.execution.unwrap().work_units;
    budget.budget.as_mut().unwrap().max_work_units = work - 1;
    let response = client
        .clone()
        .rank_modules(support::request(
            rank_request(&budget, vec![part.clone()]),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(
        matches!(&response.result, Some(p::rank_modules_response::Result::NoProgress(stop)) if stop.reason == work_limit),
        "{work}: {response:?}"
    );
    // A part of another query, revision or shape, or with a name match that covers no term, is
    // an invalid request, also on a budget of one unit.
    let mut other = request.clone();
    other.query = Some(text("session retry"));
    for (query, part) in [
        (other.query.clone(), part.clone()),
        (
            request.query.clone(),
            p::ModuleStatisticsPart {
                revision: part.revision + 1,
                ..part.clone()
            },
        ),
        (
            request.query.clone(),
            p::ModuleStatisticsPart {
                field_tokens: vec![1; 3],
                ..part.clone()
            },
        ),
        (
            request.query.clone(),
            p::ModuleStatisticsPart {
                names: vec![p::RepositoryNameMatch {
                    repository_id: 42,
                    namespace: "acme".into(),
                    leaf: true,
                    covered: 0,
                }],
                ..part.clone()
            },
        ),
    ] {
        let mut rank = rank_request(&request, vec![part]);
        rank.query = query;
        rank.budget.as_mut().unwrap().max_work_units = 1;
        let status = client
            .clone()
            .rank_modules(support::request(rank, Duration::from_secs(10)))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");
    }
    // More parts than a search has groups, one per pinned repository at most.
    use prost::Message;
    let over = rank_request(
        &request,
        vec![part; corfedo_search::MAX_SCOPE_REPOSITORIES + 1],
    );
    assert!(over.encoded_len() <= corfedo_protocol::MAX_MESSAGE_BYTES);
    let status = client
        .clone()
        .rank_modules(support::request(over, Duration::from_secs(10)))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert!(
        status.message().contains("module statistics parts"),
        "{status:?}"
    );
    shutdown.await;
}

/// The module at a repository's root is `.`: RankModules returns its key with the directory `.`,
/// and a search with that module supplied gives the root file its rank.
#[tokio::test(flavor = "multi_thread")]
async fn the_root_module_is_named_dot_in_the_rounds_and_in_a_search() {
    let root = tempfile::tempdir().unwrap();
    let output = build_repository(
        root.path(),
        41,
        42,
        &[
            ("session_token.rs", "pub fn session_token() {}\n"),
            ("src/alpha/x.rs", "fn run() { session(); token(); }\n"),
        ],
        1024 * 1024,
    );
    let (node, client, pins, shutdown) =
        serving_node(root.path(), node_config(root.path()), &[output]).await;
    let _index = indexed(&node, &pins).await;
    let mut request = search();
    request.query = Some(text("session token"));
    let statistics = client
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::module_statistics_response::Result::Statistics(result)) = statistics.result else {
        panic!("statistics: {statistics:?}")
    };
    let candidates = client
        .clone()
        .rank_modules(support::request(
            rank_request(&request, vec![result.statistics.unwrap()]),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::rank_modules_response::Result::Candidates(candidates)) = candidates.result else {
        panic!("candidates: {candidates:?}")
    };
    let root_key = (candidates.modules.iter())
        .map(|m| &m.order)
        .find(|order| order[13..] == *b".")
        .unwrap_or_else(|| panic!("the root module: {candidates:?}"));
    let module = corfedo_search::order::parse_module(root_key).unwrap();
    assert_eq!(module.key.repository_id.get(), 42);
    assert_eq!(module.key.directory, ".");
    request.module_ranking = Some(p::ModuleRanking {
        modules: vec![p::ModuleRank {
            repository_id: 42,
            directory: module.key.directory,
            rank: 4,
        }],
    });
    let response = client
        .clone()
        .search(support::request(request, Duration::from_secs(10)))
        .await
        .unwrap()
        .into_inner();
    let (mut files, ranking) = ranked_paths(&response);
    assert_eq!(ranking, p::ModuleRankingSource::Supplied as i32);
    files.sort();
    assert_eq!(
        files,
        [
            ("session_token.rs".into(), 4),
            ("src/alpha/x.rs".into(), 100)
        ]
    );
    shutdown.await;
}
