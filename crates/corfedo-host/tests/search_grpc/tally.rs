use crate::node::*;
use crate::support::{self, *};
use corfedo_host::search::Node;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// A step's file counts per repository and per language.
type Totals = (BTreeMap<u64, u64>, BTreeMap<String, u64>);

fn totals(step: &p::TallyStep) -> Totals {
    (
        step.repositories
            .iter()
            .map(|r| (r.repository_id, r.files))
            .collect(),
        step.languages
            .iter()
            .map(|l| (l.language.clone(), l.files))
            .collect(),
    )
}

/// The first of `budgets` with which every step of the engine's walk of `request` from its
/// start progresses.
fn smallest_progressing_budget(
    node: &Node,
    request: &p::TallyRequest,
    budgets: impl IntoIterator<Item = u64>,
) -> u64 {
    let mut request = request.clone();
    budgets
        .into_iter()
        .find(|&units| {
            request.budget.as_mut().unwrap().max_work_units = units;
            request.after.clear();
            for _ in 0..1_000 {
                match engine_tally(node, &request).result {
                    Some(p::tally_response::Result::Step(step)) if step.next.is_empty() => {
                        return true;
                    }
                    Some(p::tally_response::Result::Step(step)) => request.after = step.next,
                    _ => return false,
                }
            }
            false
        })
        .unwrap()
}

/// The steps of a tally walk and their summed counts.
struct TallyWalk {
    steps: usize,
    files: u64,
    totals: Totals,
}

/// Follows `next` over gRPC from the start of `request` with `units` per step. Each step is the
/// engine's step and stays within the budget; each step but the last stops at the work limit,
/// moves the position forward and names the repository it stopped in, which no repository it
/// counted follows and none a later step counts precedes.
async fn tally_walk(
    node: &Node,
    client: &p::engine_query_client::EngineQueryClient<tonic::transport::Channel>,
    request: &p::TallyRequest,
    units: u64,
) -> TallyWalk {
    let mut request = request.clone();
    request.budget.as_mut().unwrap().max_work_units = units;
    request.after.clear();
    let mut walk = TallyWalk {
        steps: 0,
        files: 0,
        totals: Default::default(),
    };
    let mut reached = 0;
    loop {
        let response = client
            .clone()
            .tally(support::request(request.clone(), Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(untimed(response.clone()), engine_tally(node, &request));
        let Some(p::tally_response::Result::Step(step)) = response.result else {
            panic!("tally step")
        };
        assert!(step.execution.as_ref().unwrap().work_units <= units);
        walk.steps += 1;
        walk.files += step.files;
        let (repositories, languages) = totals(&step);
        assert!(repositories.keys().all(|&repository| repository >= reached));
        if step.next.is_empty() {
            assert_eq!(step.next_repository_id, 0);
        } else {
            assert!(step.next_repository_id >= reached.max(1));
            assert!(
                repositories
                    .keys()
                    .all(|&repository| repository <= step.next_repository_id)
            );
            reached = step.next_repository_id;
        }
        for (repository, count) in repositories {
            *walk.totals.0.entry(repository).or_insert(0) += count;
        }
        for (language, count) in languages {
            *walk.totals.1.entry(language).or_insert(0) += count;
        }
        if step.next.is_empty() {
            return walk;
        }
        assert!(
            step.execution
                .unwrap()
                .partial_reasons
                .contains(&(p::PartialReason::WorkLimit as i32))
        );
        assert!(step.next > request.after);
        request.after = step.next;
    }
}

#[tokio::test]
async fn tally_steps_over_grpc_are_the_engine_steps_and_add_up_to_the_tally() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let sources: Vec<(String, String)> = (0..60)
        .map(|i| {
            let extension = ["rs", "go", "py", "txt"][i % 4];
            let body = if i % 3 == 0 {
                format!("fn f{i}() {{ nothing(); }}\n")
            } else {
                format!("fn f{i}() {{ needle(); }}\n{}", "// pad\n".repeat(i % 7))
            };
            (format!("src/d{}/f{i:02}.{extension}", i % 5), body)
        })
        .collect();
    let files: Vec<(&str, &str)> = sources
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let output = build(root.path(), 41, &files, 1024);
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
    compacted(&node).await;
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel);
    let client = query.clone();
    let tally = |request: p::TallyRequest| {
        let mut query = client.clone();
        async move {
            query
                .tally(support::request(request, Duration::from_secs(5)))
                .await
        }
    };
    // One unbounded step is the engine's tally of the same request.
    let whole = tally(tally_request()).await.unwrap().into_inner();
    assert_eq!(
        untimed(whole.clone()),
        engine_tally(&node, &tally_request())
    );
    let Some(p::tally_response::Result::Step(whole)) = whole.result else {
        panic!("tally step")
    };
    assert!(whole.next.is_empty());
    assert_eq!(whole.files, 40);
    assert_eq!(whole.repositories.len(), 1);
    assert_eq!(
        whole
            .languages
            .iter()
            .map(|l| l.language.as_str())
            .collect::<Vec<_>>(),
        ["go", "python", "rust", "text"]
    );
    assert!(whole.execution.as_ref().unwrap().artifacts_examined > 2);
    // The smallest budget, in steps of 100 units, with which every step of the walk progresses.
    let units = smallest_progressing_budget(&node, &tally_request(), (100..20_000).step_by(100));
    // Following `next` with that budget takes several steps, each the engine's step, and
    // their counts add up to the tally.
    let walk = tally_walk(&node, &query, &tally_request(), units).await;
    assert!(walk.steps > 2, "{} steps at {units} units", walk.steps);
    assert_eq!(walk.files, whole.files);
    assert_eq!(walk.totals, totals(&whole));
    // A budget that cannot pass one candidate returns the stop as a result of an OK response.
    let mut exhausted = tally_request();
    exhausted.budget.as_mut().unwrap().max_work_units = 1;
    let response = tally(exhausted).await.unwrap().into_inner();
    let Some(p::tally_response::Result::NoProgress(stopped)) = response.result else {
        panic!("no progress result")
    };
    assert_eq!(stopped.reason, p::PartialReason::WorkLimit as i32);
    let execution = stopped.execution.unwrap();
    assert_eq!(
        execution.partial_reasons,
        [p::PartialReason::WorkLimit as i32]
    );
    assert!(execution.queue_us > 0 && execution.compute_us > 0);
    // Pins the node does not hold.
    let mut missing = tally_request();
    missing.builds.as_mut().unwrap().attempts[0] += 1;
    let response = tally(missing).await.unwrap().into_inner();
    assert!(matches!(
        response.result,
        Some(p::tally_response::Result::MissingBuilds(_))
    ));
    // A search key is no tally position, and a tally key no search position.
    let page = query
        .search(support::request(search(), Duration::from_secs(5)))
        .await
        .unwrap()
        .into_inner();
    let Some(p::search_response::Result::Page(page)) = page.result else {
        panic!("search page")
    };
    let Some(p::search_result::Result::File(hit)) = page.results[0].result.clone() else {
        panic!("file result")
    };
    let mut foreign = tally_request();
    foreign.after = hit.order;
    assert_eq!(
        tally(foreign).await.unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
    let mut search_after_tally = search();
    search_after_tally.after = corfedo_search::order::tally(&corfedo_model::FilePosition {
        repository_id: corfedo_model::RepositoryId::new(42).unwrap(),
        partition: 0,
        file_ordinal: 0,
    });
    assert_eq!(
        query
            .search(support::request(search_after_tally, Duration::from_secs(5)))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    // Invalid and denied requests get the statuses and messages a search gets: an empty
    // authorized scope, a pin outside the scope, no scope, and a file policy of 0 bytes.
    let outside = p::BuildPins::from(
        [
            model_pin(),
            corfedo_model::BuildPin {
                repository_id: corfedo_model::RepositoryId::new(43).unwrap(),
                ..model_pin()
            },
        ]
        .as_slice(),
    );
    // Changes one tally and one search request alike.
    type Change = fn(&mut p::TallyRequest, &mut p::SearchRequest);
    let cases: [(Change, tonic::Code); 4] = [
        (
            |t, s| {
                t.scope.as_mut().unwrap().repository_ids.clear();
                s.scope.as_mut().unwrap().repository_ids.clear();
            },
            tonic::Code::PermissionDenied,
        ),
        (
            |t, s| {
                t.scope = None;
                s.scope = None;
            },
            tonic::Code::InvalidArgument,
        ),
        (
            |t, s| {
                t.max_file_bytes = 0;
                s.options.as_mut().unwrap().max_file_bytes = 0;
            },
            tonic::Code::InvalidArgument,
        ),
        (|_, _| {}, tonic::Code::PermissionDenied),
    ];
    for (n, (change, code)) in cases.into_iter().enumerate() {
        let (mut tally_wire, mut search_wire) = (tally_request(), search());
        change(&mut tally_wire, &mut search_wire);
        if n == 3 {
            tally_wire.builds = Some(outside.clone());
            search_wire.builds = Some(outside.clone());
        }
        let tallied = tally(tally_wire).await.unwrap_err();
        let searched = query
            .search(support::request(search_wire, Duration::from_secs(5)))
            .await
            .unwrap_err();
        assert_eq!((tallied.code(), searched.code()), (code, code), "{n}");
        if n != 2 {
            assert_eq!(tallied.message(), searched.message(), "{n}");
        }
    }
    // A query the engine does not run is an OK response with the reason, for both: a text of
    // only short and common words, and a regex that does not parse.
    let queries = [
        (
            p::search_ast::Node::Text(p::TextNode {
                text: "fn the".into(),
            }),
            p::QueryError::NoTerms,
        ),
        (
            p::search_ast::Node::Regex(p::RegexNode {
                pattern: "needle(".into(),
                field: None,
                case_mode: p::CaseMode::Yes as i32,
            }),
            p::QueryError::InvalidRegex,
        ),
    ];
    for (node, reason) in queries {
        let invalid = Some(p::InvalidQuery {
            reason: reason as i32,
        });
        let (mut tally_wire, mut search_wire) = (tally_request(), search());
        tally_wire.query = Some(p::SearchAst {
            node: Some(node.clone()),
        });
        search_wire.query = Some(p::SearchAst { node: Some(node) });
        let tallied = tally(tally_wire).await.unwrap().into_inner();
        assert_eq!(
            tallied.result,
            invalid.map(p::tally_response::Result::InvalidQuery),
            "{reason:?}"
        );
        let searched = query
            .search(support::request(search_wire, Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            searched.result,
            invalid.map(p::search_response::Result::InvalidQuery),
            "{reason:?}"
        );
    }
    // Text nodes without terms leave the query, which runs as the rest; every step and page
    // names their texts once each, in tree order.
    let text = |text: &str| p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode { text: text.into() })),
    };
    let unsearched = Some(p::SearchAst {
        node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
            children: vec![
                tally_request().query.unwrap(),
                text("fn"),
                text("is it"),
                text("fn"),
            ],
        })),
    });
    let mut stepped = tally_request();
    stepped.query = unsearched.clone();
    stepped.budget.as_mut().unwrap().max_work_units = units;
    let mut files = 0;
    for step in 0.. {
        let Some(p::tally_response::Result::Step(result)) =
            tally(stepped.clone()).await.unwrap().into_inner().result
        else {
            panic!("tally step")
        };
        assert_eq!(result.unsearched_texts, ["fn", "is it"], "{step}");
        files += result.files;
        if result.next.is_empty() {
            assert!(step > 0);
            break;
        }
        stepped.after = result.next;
    }
    assert_eq!(files, whole.files);
    let mut paged = search();
    paged.query = unsearched;
    paged.options.as_mut().unwrap().page_size = 30;
    let mut results = 0;
    for page in 0.. {
        let Some(p::search_response::Result::Page(result)) = query
            .search(support::request(paged.clone(), Duration::from_secs(5)))
            .await
            .unwrap()
            .into_inner()
            .result
        else {
            panic!("search page")
        };
        assert_eq!(result.unsearched_texts, ["fn", "is it"], "{page}");
        results += result.results.len() as u64;
        if result.next.is_empty() {
            assert!(page > 0);
            break;
        }
        paged.after = result.next;
    }
    assert_eq!(results, whole.files);
    // A query whose text nodes all have terms has none.
    let Some(p::tally_response::Result::Step(result)) =
        tally(tally_request()).await.unwrap().into_inner().result
    else {
        panic!("tally step")
    };
    assert!(result.unsearched_texts.is_empty());
    stop.cancel();
    server.await.unwrap().unwrap();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stopped_tally_steps_on_a_node_that_fans_out_add_up_to_the_tally() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    // About 2.6 MB of candidates in shards of at most 300 KB: the node's pool fans out.
    let sources: Vec<(String, String)> = (0..40)
        .map(|i| {
            let tail = if i % 4 == 3 { "nothing" } else { "needle" };
            (
                format!("src/f{i:02}.rs"),
                format!("{}fn f() {{ {tail}(); }}\n", "let x = 1;\n".repeat(6_000)),
            )
        })
        .collect();
    let files: Vec<(&str, &str)> = sources
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let output = build(root.path(), 41, &files, 300_000);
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
    compacted(&node).await;
    // The fixture fans out: an idle pool with the node's limits grants a worker to the step.
    let (pool, granted) = counting_pool(&node);
    assert!(node.workers.limits().threads > 0);
    let whole_request = tally_request();
    node.search()
        .tally_with_workers(
            corfedo_search::TallyRequest::try_from(&whole_request).unwrap(),
            corfedo_search::Cancellation::default(),
            Instant::now() + Duration::from_secs(60),
            Some(&pool),
        )
        .unwrap();
    assert!(granted.load(std::sync::atomic::Ordering::Acquire) > 0);
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel);
    let whole = query
        .tally(support::request(
            whole_request.clone(),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::tally_response::Result::Step(whole)) = whole.result else {
        panic!("tally step")
    };
    assert!(whole.next.is_empty());
    assert_eq!(whole.files, 30);
    assert!(whole.execution.as_ref().unwrap().artifacts_examined > 4);
    // The smallest budget, in steps of 250 units, with which a single-thread step progresses
    // from every position of the walk, so that a step with workers does too.
    let snapshot = node.search().registry().snapshot(TENANT.parse().unwrap());
    let mut positions = vec![None];
    for (_, shards) in snapshot.active() {
        for shard in shards {
            let partition = shard.reference().partition().unwrap().ordinal();
            positions.extend((0..shard.reader.file_count()).chain([u32::MAX]).map(
                |file_ordinal| {
                    Some(corfedo_model::FilePosition {
                        repository_id: corfedo_model::RepositoryId::new(42).unwrap(),
                        partition,
                        file_ordinal,
                    })
                },
            ));
        }
    }
    let units = (250..whole.execution.as_ref().unwrap().work_units)
        .step_by(250)
        .find(|&units| {
            positions.iter().all(|after| {
                let mut input = corfedo_search::TallyRequest::try_from(&whole_request).unwrap();
                input.budget.max_work_units = units;
                input.after = *after;
                node.search()
                    .tally_with_workers(
                        input,
                        corfedo_search::Cancellation::default(),
                        Instant::now() + Duration::from_secs(60),
                        None,
                    )
                    .is_ok()
            })
        })
        .unwrap();
    let mut request = whole_request;
    request.budget.as_mut().unwrap().max_work_units = units;
    let (mut steps, mut files) = (0, 0);
    loop {
        let response = query
            .tally(support::request(request.clone(), Duration::from_secs(10)))
            .await
            .unwrap()
            .into_inner();
        let Some(p::tally_response::Result::Step(step)) = response.result else {
            panic!("tally step after {:?}", request.after)
        };
        let execution = step.execution.unwrap();
        assert!(execution.work_units <= units && execution.compute_us > 0);
        steps += 1;
        files += step.files;
        if step.next.is_empty() {
            break;
        }
        assert!(
            execution
                .partial_reasons
                .contains(&(p::PartialReason::WorkLimit as i32))
        );
        assert!(step.next > request.after);
        request.after = step.next;
    }
    assert!(steps > 5, "{steps}");
    assert_eq!(files, whole.files);
    stop.cancel();
    server.await.unwrap().unwrap();
    scheduler.await.unwrap().unwrap();
}
