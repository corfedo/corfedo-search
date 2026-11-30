use crate::node::*;
use crate::support::{self, *};
use corfedo_host::search::{Node, server::Services};
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn all_services_scope_validation_and_hydration_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        41,
        &[("src/lib.rs", "pub fn alpha_search() -> bool { true }\n")],
        4096,
    );
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel.clone());
    let mut invalid = search();
    invalid.query = None;
    assert_eq!(
        query
            .search(support::request(invalid, Duration::from_secs(5)))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    let mut invalid_tenant = search();
    invalid_tenant.scope.as_mut().unwrap().tenant_id.clear();
    assert_eq!(
        query
            .search(support::request(invalid_tenant, Duration::from_secs(5)))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    let mut lone_not = search();
    lone_not.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::NotNode(Box::new(p::NotNode {
            inner: search().query.map(Box::new),
        }))),
    });
    // A query the engine does not run is an OK response with the reason.
    assert_eq!(
        query
            .search(support::request(lone_not, Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner()
            .result,
        Some(p::search_response::Result::InvalidQuery(p::InvalidQuery {
            reason: p::QueryError::UnanchoredNot as i32,
        }))
    );
    let mut complex = search();
    complex.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
            children: vec![
                search().query.unwrap(),
                p::SearchAst {
                    node: Some(p::search_ast::Node::Literal(p::LiteralNode {
                        text: "alpha".into(),
                        field: None,
                        case_mode: p::CaseMode::No as i32,
                    })),
                },
            ],
        })),
    });
    assert!(
        query
            .search(support::request(complex, Duration::from_secs(5)))
            .await
            .is_ok()
    );
    assert_eq!(
        query
            .hydrate(support::request(
                p::HydrateRequest::default(),
                Duration::from_secs(5)
            ))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    let mut denied = search();
    denied.scope.as_mut().unwrap().repository_ids.clear();
    assert_eq!(
        query
            .search(support::request(denied, Duration::from_secs(5)))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    let response = query
        .search(support::request(search(), Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    let Some(p::search_response::Result::Page(page)) = response.result else {
        panic!("search page")
    };
    // The one matching file fits one page.
    assert!(page.next.is_empty());
    assert_eq!(page.results.len(), 1);
    let execution = page.execution.as_ref().unwrap();
    assert!(execution.queue_us > 0 && execution.compute_us > 0);
    let Some(p::search_result::Result::File(hit)) = page.results[0].result.clone() else {
        panic!("file result")
    };
    assert_eq!(hit.language, "rust");
    let mut missing = search();
    missing.builds.as_mut().unwrap().attempts[0] += 1;
    let response = query
        .search(support::request(missing, Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(
        response.result,
        Some(p::search_response::Result::MissingBuilds(_))
    ));
    let mut after = search();
    after.after = hit.order.clone();
    let response = query
        .search(support::request(after, Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    assert!(
        matches!(response.result, Some(p::search_response::Result::Page(p)) if p.results.is_empty() && p.next.is_empty())
    );
    // A declaration lookup or usage request whose name matcher or path regex the engine does not
    // run is an OK response with the reason, also for pins the node does not hold.
    let lookup =
        |name: p::symbol_name_matcher::Matcher, path_regex: Option<&str>| p::SymbolLookupRequest {
            scope: search().scope,
            builds: search().builds,
            name: Some(p::SymbolNameMatcher {
                matcher: Some(name),
            }),
            path_regex: path_regex.map(Into::into),
            page_size: 10,
            max_file_bytes: 1024 * 1024,
            budget: search().budget,
            ..Default::default()
        };
    let regex = |pattern: &str| {
        p::symbol_name_matcher::Matcher::Regex(p::TextMatcher {
            text: pattern.into(),
            case_mode: p::CaseMode::Yes as i32,
        })
    };
    let usages = |name: &str, path_regex: Option<&str>| p::FindUsagesRequest {
        scope: search().scope,
        builds: search().builds,
        name: name.into(),
        path_regex: path_regex.map(Into::into),
        page_size: 10,
        max_file_bytes: 1024 * 1024,
        budget: search().budget,
        ..Default::default()
    };
    let unpinned = |mut builds: Option<p::BuildPins>| {
        builds.as_mut().unwrap().attempts[0] += 1;
        builds
    };
    let invalid = |reason: p::QueryError| {
        Some(p::InvalidQuery {
            reason: reason as i32,
        })
    };
    let words = p::symbol_name_matcher::Matcher::Words(p::NameWords {
        words: vec![],
        phrase: false,
    });
    for (request, reason) in [
        (lookup(regex("alpha("), None), p::QueryError::InvalidRegex),
        (
            lookup(regex("alpha"), Some("src/(")),
            p::QueryError::InvalidRegex,
        ),
        (lookup(regex("alpha"), Some("")), p::QueryError::EmptyLeaf),
        (lookup(words, None), p::QueryError::NameWordCount),
        (
            p::SymbolLookupRequest {
                builds: unpinned(search().builds),
                ..lookup(regex("alpha("), None)
            },
            p::QueryError::InvalidRegex,
        ),
    ] {
        let response = query
            .lookup_symbols(support::request(request, Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            response.result,
            invalid(reason).map(p::symbol_lookup_response::Result::InvalidQuery),
            "{reason:?}"
        );
    }
    for (request, reason) in [
        (
            usages("alpha_search", Some("src/(")),
            p::QueryError::InvalidRegex,
        ),
        (
            usages("alpha_search", Some(&"a".repeat(257))),
            p::QueryError::TooLong,
        ),
        (
            p::FindUsagesRequest {
                builds: unpinned(search().builds),
                ..usages("alpha_search", Some("src/("))
            },
            p::QueryError::InvalidRegex,
        ),
    ] {
        let response = query
            .find_usages(support::request(request, Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            response.result,
            invalid(reason).map(p::find_usages_response::Result::InvalidQuery),
            "{reason:?}"
        );
    }
    // The valid requests run; a request a user cannot send stays INVALID_ARGUMENT.
    let found = query
        .lookup_symbols(support::request(
            lookup(regex("^alpha"), Some("^src/")),
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(
        matches!(found.result, Some(p::symbol_lookup_response::Result::Page(page)) if page.hits.len() == 1)
    );
    let used = query
        .find_usages(support::request(
            usages("alpha_search", Some("^src/")),
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(
        used.result,
        Some(p::find_usages_response::Result::Page(_))
    ));
    let nameless = p::SymbolLookupRequest {
        name: None,
        ..lookup(regex("alpha"), None)
    };
    for status in [
        query
            .lookup_symbols(support::request(nameless, Duration::from_secs(5)))
            .await
            .unwrap_err(),
        query
            .find_usages(support::request(
                usages("alpha search", None),
                Duration::from_secs(5),
            ))
            .await
            .unwrap_err(),
    ] {
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
    }
    // A work budget that cannot pass the request's position returns the stop, with its
    // execution, as a result of an OK response.
    let mut exhausted = search();
    exhausted.budget.as_mut().unwrap().max_work_units = 1;
    let response = query
        .search(support::request(exhausted, Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    let Some(p::search_response::Result::NoProgress(stopped)) = response.result else {
        panic!("no progress result")
    };
    assert_eq!(stopped.reason, p::PartialReason::WorkLimit as i32);
    let execution = stopped.execution.unwrap();
    assert_eq!(
        execution.partial_reasons,
        [p::PartialReason::WorkLimit as i32]
    );
    assert_eq!(execution.artifacts_examined, 0);
    assert!(execution.queue_us > 0 && execution.compute_us > 0);

    let hydrated = query
        .hydrate(support::request(
            p::HydrateRequest {
                scope: search().scope,
                builds: search().builds,
                targets: vec![p::HydrateTarget {
                    file: hit.position,
                    range: Some(p::ByteRange { start: 0, end: 0 }),
                    symbol_ordinal: None,
                }],
                snippet_bytes: 128,
                budget: search().budget,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(hydrated.matches[0].status, p::ReadStatus::Found as i32);
    assert_eq!(hydrated.matches[0].language, "rust");
    let mut content = p::engine_content_client::EngineContentClient::new(channel.clone());
    // The hit's reference addresses the file by build and path.
    let file = hit.file.clone();
    assert_eq!(file.as_ref().unwrap().build, Some(pin()));
    let read = content
        .read_file(support::request(
            p::ReadFileRequest {
                scope: search().scope,
                file: file.clone(),
                range: None,
                max_bytes: 4096,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    // The whole file is returned, so its lines run from 1 to the file's line count.
    assert_eq!(read.start_line, 1);
    assert!(read.line_count > 0);
    assert_eq!(read.end_line, read.line_count);
    assert!(!read.last_line_partial);
    assert!(
        String::from_utf8(read.content.clone())
            .unwrap()
            .contains("alpha_search")
    );
    let first = content
        .read_file(support::request(
            p::ReadFileRequest {
                scope: search().scope,
                file: file.clone(),
                range: Some(p::read_file_request::Range::Lines(p::LineRange {
                    start: 1,
                    end: Some(1),
                })),
                max_bytes: 4096,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((first.start_line, first.end_line), (1, 1));
    assert!(read.content.starts_with(&first.content));
    let mut missing = file.clone().unwrap();
    missing.path = "missing/file.rs".into();
    let missing = content
        .read_file(support::request(
            p::ReadFileRequest {
                scope: search().scope,
                file: Some(missing),
                range: None,
                max_bytes: 4096,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(missing.status, p::ReadStatus::NotFound as i32);
    let symbols = content
        .list_symbols(support::request(
            p::ListSymbolsRequest {
                scope: search().scope,
                file: file.clone(),
                page_size: 100,
                continuation: None,
                budget: search().budget,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(symbols.symbols.len(), 1);
    let tree = content
        .list_tree(support::request(
            p::ListTreeRequest {
                scope: search().scope,
                build: Some(pin()),
                directory: String::new(),
                page_size: 100,
                continuation: None,
                budget: search().budget,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(!tree.entries.is_empty());
    let chunks = content
        .read_chunks(support::request(
            p::ReadChunksRequest {
                scope: search().scope,
                file: file.clone(),
                spans: vec![p::ByteRange { start: 7, end: 19 }],
                options: Some(p::ChunkOptions {
                    context_lines: 1,
                    max_chunks: 10,
                    max_bytes: 4096,
                }),
                budget: search().budget,
            },
            Duration::from_secs(5),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(chunks.status, p::ReadStatus::Found as i32);
    assert!(!chunks.chunks.is_empty());
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel);
    assert_eq!(
        health
            .check(tonic_health::pb::HealthCheckRequest {
                service: "corfedo.engine.v1.EngineQuery".into()
            })
            .await
            .unwrap()
            .get_ref()
            .status,
        1
    );
    stop.cancel();
    server.await.unwrap().unwrap();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn symbol_lookup_pages_follow_after_with_the_same_totals() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        41,
        &[
            (
                "src/lib.rs",
                "pub fn alpha_one() {}\npub fn alpha_two() {}\npub fn beta() {}\n",
            ),
            ("tools/alpha.py", "def alpha_three():\n    pass\n"),
        ],
        4096,
    );
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel);
    let lookup = |after: Vec<u8>| p::SymbolLookupRequest {
        scope: search().scope,
        builds: search().builds,
        name: Some(p::SymbolNameMatcher {
            matcher: Some(p::symbol_name_matcher::Matcher::Regex(p::TextMatcher {
                text: "^alpha_".into(),
                case_mode: p::CaseMode::Yes as i32,
            })),
        }),
        page_size: 1,
        max_file_bytes: 1024 * 1024,
        budget: search().budget,
        after,
        ..Default::default()
    };
    let mut pages = vec![];
    let mut after = vec![];
    loop {
        let response = query
            .lookup_symbols(support::request(lookup(after), Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner();
        let Some(p::symbol_lookup_response::Result::Page(page)) = response.result else {
            panic!("lookup page")
        };
        assert!(page.execution.as_ref().unwrap().partial_reasons.is_empty());
        let more = page.has_more;
        after = page.hits.last().unwrap().order.clone();
        pages.push(page);
        if !more {
            break;
        }
    }
    // One hit per page in order key order, each page with the totals of the whole scope.
    assert_eq!(pages.len(), 3);
    assert!(
        pages
            .windows(2)
            .all(|w| w[0].hits[0].order < w[1].hits[0].order)
    );
    let totals = pages[0].totals.clone().unwrap();
    assert!(pages.iter().all(|page| page.totals == Some(totals.clone())));
    assert_eq!(totals.declarations, 3);
    assert_eq!(
        totals
            .repositories
            .iter()
            .map(|r| (r.repository_id, r.declarations))
            .collect::<Vec<_>>(),
        [(42, 3)]
    );
    assert_eq!(
        totals
            .languages
            .iter()
            .map(|l| (l.language.as_str(), l.declarations))
            .collect::<Vec<_>>(),
        [("python", 1), ("rust", 2)]
    );
    // After the last hit the page is empty and keeps the totals.
    let response = query
        .lookup_symbols(support::request(lookup(after), Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    let Some(p::symbol_lookup_response::Result::Page(last)) = response.result else {
        panic!("lookup page")
    };
    assert!(last.hits.is_empty() && !last.has_more);
    assert_eq!(last.totals, Some(totals));
    // A key that is not a declaration order key is a malformed request.
    let mut usage = pages[0].hits[0].order.clone();
    usage[0] = 4;
    for key in [usage, pages[0].hits[0].order[..28].to_vec()] {
        let status = query
            .lookup_symbols(support::request(lookup(key), Duration::from_secs(5)))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
    }
    stop.cancel();
    server.await.unwrap().unwrap();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn output_truncated_page_fits_the_node_transport_bound() {
    use p::engine_query_server::EngineQuery;
    use prost::Message;
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let text = format!("alpha {}\n", "x".repeat(20000)).repeat(2);
    let paths: Vec<_> = (0..200).map(|i| format!("src/f{i:03}.rs")).collect();
    let files: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), text.as_str()))
        .collect();
    let output = build(root.path(), 41, &files, 128 * 1024);
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(29), ready(&node))
        .await
        .unwrap_or_else(|_| panic!("readiness: {:?}", node.readiness()));
    let mut request = search();
    request.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::Literal(p::LiteralNode {
            text: "alpha".into(),
            field: None,
            case_mode: p::CaseMode::Auto as i32,
        })),
    });
    request.options.as_mut().unwrap().page_size = 200;
    request.options.as_mut().unwrap().snippet_bytes = 16 * 1024;
    let response = Services { node }
        .search(support::request(request, Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    assert!(response.encoded_len() < 4 * 1024 * 1024);
    let Some(p::search_response::Result::Page(page)) = response.result else {
        panic!("page required")
    };
    assert!(page.results.len() < 200);
    // A full response continues after the last result it holds.
    let Some(p::search_result::Result::File(last)) = &page.results.last().unwrap().result else {
        panic!("file result")
    };
    assert!(page.next >= last.order);
    assert!(
        page.execution
            .unwrap()
            .partial_reasons
            .contains(&(p::PartialReason::OutputTruncated as i32))
    );
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_segment_responses_are_not_delayed_by_nagle() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let text = format!("fn alpha() {{ {} }}\n", "x".repeat(1000)).repeat(200);
    let output = build(
        root.path(),
        41,
        &[("src/lib.rs", text.as_str())],
        1024 * 1024,
    );
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    let (server, endpoint) = serve_node(&node, &stop).await;
    let channel = endpoint.tcp_nodelay(true).connect().await.unwrap();
    let mut query = p::engine_query_client::EngineQueryClient::new(channel.clone());
    let response = query
        .search(support::request(search(), Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    let Some(p::search_response::Result::Page(page)) = response.result else {
        panic!("page required")
    };
    let Some(p::search_result::Result::File(hit)) = page.results[0].result.clone() else {
        panic!("file hit required")
    };
    let file = hit.file;
    let mut content = p::engine_content_client::EngineContentClient::new(channel);
    let mut elapsed = Vec::new();
    for _ in 0..20 {
        let started = Instant::now();
        let read = content
            .read_file(support::request(
                p::ReadFileRequest {
                    scope: search().scope,
                    file: file.clone(),
                    range: None,
                    max_bytes: 1024 * 1024,
                },
                Duration::from_secs(5),
            ))
            .await
            .unwrap()
            .into_inner();
        elapsed.push(started.elapsed());
        assert_eq!(read.content.len(), text.len());
    }
    elapsed.sort();
    // A response held behind the peer's delayed acknowledgement takes at least 40 ms.
    assert!(
        elapsed[elapsed.len() / 2] < Duration::from_millis(20),
        "{elapsed:?}"
    );
    stop.cancel();
    server.await.unwrap().unwrap();
    scheduler.await.unwrap().unwrap();
}
