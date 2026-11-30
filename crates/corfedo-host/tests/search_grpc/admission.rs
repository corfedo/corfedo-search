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

#[tokio::test]
async fn rpc_deadline_while_queued_and_admission_saturation() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.compute_slots = 1;
    config.compute_queue = 1;
    let node = Node::open(config, Default::default()).unwrap();
    assign(&node, snapshot(&node.identity, 1, None))
        .await
        .unwrap();
    let release = hold_compute_slot(&node).await;
    let stop = CancellationToken::new();
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel);
    let error = query
        .search(support::request(search(), Duration::ZERO))
        .await
        .unwrap_err();
    assert!(matches!(
        error.code(),
        tonic::Code::DeadlineExceeded | tonic::Code::Cancelled
    ));
    release.await;
    stop.cancel();
    server.await.unwrap().unwrap();
}

/// A search or tally whose step deadline (the budget's `deadline_ms`) passes while it waits for
/// the only compute slot leaves the queue then, although its call deadline is far away, and
/// releases its admission permit.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_queued_past_its_step_deadline_leaves_the_queue() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.compute_slots = 1;
    config.compute_queue = 1;
    let node = Node::open(config, Default::default()).unwrap();
    assign(&node, snapshot(&node.identity, 1, None))
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel);
    for kind in ["search", "tally"] {
        // Hold the only compute slot until the request has its answer.
        let release = hold_compute_slot(&node).await;
        // The call deadline is 30 seconds away: the step deadline ends the wait.
        let call = async {
            if kind == "search" {
                let mut request = search();
                request.budget.as_mut().unwrap().deadline_ms = 1;
                query
                    .search(support::request(request, Duration::from_secs(30)))
                    .await
                    .map(drop)
            } else {
                let mut request = tally_request();
                request.budget.as_mut().unwrap().deadline_ms = 1;
                query
                    .tally(support::request(request, Duration::from_secs(30)))
                    .await
                    .map(drop)
            }
        };
        let answer = tokio::time::timeout(Duration::from_secs(10), call).await;
        let activity = node.compute.activity();
        // The holder is released before the checks, so a wait that the step deadline does not
        // end fails the test instead of holding the slot.
        release.await;
        let status = answer
            .unwrap_or_else(|_| panic!("the step deadline ends the queue wait of the {kind}"))
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::DeadlineExceeded, "{kind}");
        assert_eq!(status.message(), "compute queue deadline", "{kind}");
        // Only the holder keeps its slot and admission permit.
        assert_eq!(activity, (1, 0), "{kind}");
    }
    stop.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_finishes_running_searches_rejects_new_ones_and_stops_search_workers() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.compute_slots = 4;
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let files: Vec<_> = (0..6)
        .map(|i| {
            (
                format!("src/f{i}.rs"),
                format!("fn alpha_{i}() {{ alpha() }}\n"),
            )
        })
        .collect();
    let files: Vec<_> = files
        .iter()
        .map(|(p, v)| (p.as_str(), v.as_str()))
        .collect();
    let output = build(root.path(), 41, &files, 1024);
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    assert!(node.workers.limits().query_threads > 1);
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    let mut wire = search();
    wire.query = Some(p::SearchAst {
        node: Some(p::search_ast::Node::Literal(p::LiteralNode {
            text: "alpha".into(),
            field: None,
            case_mode: p::CaseMode::No as i32,
        })),
    });
    let run = |node: Arc<Node>, wire: p::SearchRequest, gate: Option<Arc<std::sync::Barrier>>| {
        let until = Instant::now() + Duration::from_secs(30);
        let n = node.clone();
        async move {
            node.compute
                .run(until, until, move |cancel| {
                    if let Some(gate) = gate {
                        gate.wait();
                        gate.wait();
                    }
                    let input: corfedo_search::SearchRequest = (&wire).try_into().unwrap();
                    let page = n.search().search_until(None, input, cancel, until).unwrap();
                    Ok((page.results, page.next, page.execution.complete()))
                })
                .await
        }
    };
    let expected = run(node.clone(), wire.clone(), None).await.unwrap();
    assert!(expected.2 && expected.1.is_none() && expected.0.len() == 6);

    // A search admitted before the drain waits inside its compute slot.
    let gate = Arc::new(std::sync::Barrier::new(2));
    let running = tokio::spawn(run(node.clone(), wire.clone(), Some(gate.clone())));
    let entered = gate.clone();
    tokio::task::spawn_blocking(move || entered.wait())
        .await
        .unwrap();
    let draining = tokio::spawn({
        let node = node.clone();
        async move { node.drain().await }
    });
    // New requests are rejected once admission stops.
    tokio::time::timeout(Duration::from_secs(10), async {
        while run(node.clone(), wire.clone(), None).await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(node.compute.try_acquire_slot().is_none());
    assert!(!draining.is_finished());
    // The running search completes with full results, and the drain then stops the worker pool
    // threads.
    tokio::task::spawn_blocking(move || gate.wait())
        .await
        .unwrap();
    assert_eq!(running.await.unwrap().unwrap(), expected);
    tokio::time::timeout(Duration::from_secs(10), draining)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(node.workers.busy(), 0);
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_is_not_serving_rejects_a_tally_as_it_rejects_a_search() {
    let root = tempfile::tempdir().unwrap();
    let node = Node::open(node_config(root.path()), Default::default()).unwrap();
    let stop = CancellationToken::new();
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let mut query = p::engine_query_client::EngineQueryClient::new(channel);
    let mut both = async || {
        let tallied = query
            .tally(support::request(tally_request(), Duration::from_secs(5)))
            .await;
        let searched = query
            .search(support::request(search(), Duration::from_secs(5)))
            .await;
        (tallied, searched)
    };
    // Before its assignments are confirmed.
    let (tallied, searched) = both().await;
    let (tallied, searched) = (tallied.unwrap_err(), searched.unwrap_err());
    assert_eq!(tallied.code(), tonic::Code::Unavailable);
    assert_eq!(
        (tallied.code(), tallied.message()),
        (searched.code(), searched.message())
    );
    // Serving, without the pinned build.
    assign(&node, snapshot(&node.identity, 1, None))
        .await
        .unwrap();
    let (tallied, _) = both().await;
    assert!(matches!(
        tallied.unwrap().into_inner().result,
        Some(p::tally_response::Result::MissingBuilds(_))
    ));
    // Draining: admission is closed.
    node.drain().await;
    let (tallied, searched) = both().await;
    let (tallied, searched) = (tallied.unwrap_err(), searched.unwrap_err());
    assert_eq!(tallied.code(), tonic::Code::ResourceExhausted);
    assert_eq!(
        (tallied.code(), tallied.message()),
        (searched.code(), searched.message())
    );
    stop.cancel();
    server.await.unwrap().unwrap();
}
