//! The ranking lane: `ModuleStatistics` and `RankModules` run on ranking slots apart from the
//! compute slots, with as many waiting places as the compute queue, in arrival order.
use crate::node::*;
use crate::support::{self, *};
use corfedo_host::search::Node;
use corfedo_protocol::engine as p;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// Waits until `admission` has `running` calls on its slots and `queued` waiting for one.
async fn activity(admission: &corfedo_runtime::Compute, running: usize, queued: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while admission.activity() != (running, queued) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("activity {:?}", admission.activity()));
}

/// Waits until the drain has closed `admission`. The drain's join closes admission and then the
/// slots, and closed slots answer a waiting or new slot acquisition with none, so once one
/// returns none, admission refuses every new call. While the slots are open, a slot this takes
/// is given back at once.
async fn closed(admission: &corfedo_runtime::Compute) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(slot) = admission.acquire_slot().await {
            drop(slot);
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the drain closes admission");
}

/// A search for `session token` over the pins of the node's build, with a step deadline far
/// enough for a call that waits for a slot.
fn ranked_search(pins: &[corfedo_model::BuildPin]) -> p::SearchRequest {
    let mut request = search();
    request.query = Some(text("session token"));
    request.builds = Some(pins.into());
    request.budget.as_mut().unwrap().deadline_ms = 30_000;
    request
}

/// A node serving a build with modules for `session token`, with `compute_slots` compute slots
/// and a compute queue of one.
async fn ranking_node(
    root: &std::path::Path,
    compute_slots: usize,
) -> (
    Arc<Node>,
    p::engine_query_client::EngineQueryClient<tonic::transport::Channel>,
    Vec<corfedo_model::BuildPin>,
    impl std::future::Future<Output = ()> + use<>,
) {
    let output = build_repository(
        root,
        41,
        42,
        &[
            ("src/zeta/x.rs", "fn run() { session(); token(); }\n"),
            ("src/zeta/session_token.rs", "pub fn session_token() {}\n"),
        ],
        1024 * 1024,
    );
    let mut config = node_config(root);
    config.compute_slots = compute_slots;
    config.compute_queue = 1;
    let (node, client, pins, shutdown) = serving_node(root, config, &[output]).await;
    indexed(&node, &pins).await;
    (node, client, pins, shutdown)
}

/// The statistics part of `request` on the node of `client`, and its execution summary.
async fn statistics(
    client: &p::engine_query_client::EngineQueryClient<tonic::transport::Channel>,
    request: &p::SearchRequest,
) -> (p::ModuleStatisticsPart, p::ExecutionSummary) {
    let response = client
        .clone()
        .module_statistics(support::request(
            statistics_request(request),
            Duration::from_secs(30),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::module_statistics_response::Result::Statistics(result)) = response.result else {
        panic!("statistics: {response:?}")
    };
    (result.statistics.unwrap(), result.execution.unwrap())
}

/// The candidates of `request` scored with `parts`, and their execution summary.
async fn candidates(
    client: &p::engine_query_client::EngineQueryClient<tonic::transport::Channel>,
    request: &p::SearchRequest,
    parts: Vec<p::ModuleStatisticsPart>,
) -> (Vec<p::RankedModule>, p::ExecutionSummary) {
    let response = client
        .clone()
        .rank_modules(support::request(
            rank_request(request, parts),
            Duration::from_secs(30),
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::rank_modules_response::Result::Candidates(result)) = response.result else {
        panic!("candidates: {response:?}")
    };
    (result.modules, result.execution.unwrap())
}

/// One ranking slot per 8 compute slots, at least one: the node's lane takes that many calls at
/// once and its next call waits, while the compute slots stay free.
#[tokio::test(flavor = "multi_thread")]
async fn the_ranking_lane_has_one_slot_per_8_compute_slots_and_at_least_one() {
    for (compute_slots, lane) in [(1, 1), (7, 1), (8, 1), (15, 1), (16, 2), (17, 2), (256, 32)] {
        let root = tempfile::tempdir().unwrap();
        let mut config = node_config(root.path());
        config.compute_slots = compute_slots;
        config.compute_queue = 1;
        assert_eq!(config.ranking_slots(), lane, "{compute_slots}");
        let node = Node::open(config, Default::default()).unwrap();
        let mut held = vec![];
        for _ in 0..lane {
            let hold = tokio::time::timeout(Duration::from_secs(10), hold_slot(&node.ranking));
            held.push(hold.await.expect("a free ranking slot"));
        }
        // The next call waits, inside its closure if it got a slot.
        let gate = Arc::new(std::sync::Barrier::new(2));
        let next = tokio::spawn({
            let (ranking, gate) = (node.ranking.clone(), gate.clone());
            let until = Instant::now() + Duration::from_secs(30);
            async move {
                ranking
                    .run(until, until, move |_| {
                        gate.wait();
                        Ok(())
                    })
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while node.ranking.activity().0 + node.ranking.activity().1 < lane + 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(node.ranking.activity(), (lane, 1), "{compute_slots}");
        assert_eq!(node.compute.activity(), (0, 0), "{compute_slots}");
        for release in held {
            release.await;
        }
        tokio::task::spawn_blocking(move || gate.wait())
            .await
            .unwrap();
        next.await.unwrap().unwrap();
    }
}

/// With every compute slot busy and the compute queue full, so that a search is refused, both
/// rounds answer on the ranking lane, which takes no compute place.
#[tokio::test(flavor = "multi_thread")]
async fn a_ranking_call_answers_while_every_compute_place_is_taken() {
    let root = tempfile::tempdir().unwrap();
    let (node, client, pins, shutdown) = ranking_node(root.path(), 1).await;
    let request = ranked_search(&pins);
    let release = hold_compute_slot(&node).await;
    let waiting = tokio::spawn({
        let (client, request) = (client.clone(), request.clone());
        async move {
            client
                .clone()
                .search(support::request(request, Duration::from_secs(30)))
                .await
        }
    });
    activity(&node.compute, 1, 1).await;
    let refused = client
        .clone()
        .search(support::request(request.clone(), Duration::from_secs(30)))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::ResourceExhausted);
    let (part, _) = statistics(&client, &request).await;
    let (modules, _) = candidates(&client, &request, vec![part]).await;
    assert!(!modules.is_empty());
    assert_eq!(node.compute.activity(), (1, 1));
    release.await;
    let page = waiting.await.unwrap().unwrap().into_inner();
    assert!(
        matches!(page.result, Some(p::search_response::Result::Page(_))),
        "{page:?}"
    );
    shutdown.await;
}

/// With the ranking slot busy and its waiting place taken, the next ranking call is refused as
/// compute admission refuses, while a search is still admitted.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_ranking_lane_refuses_a_ranking_call_and_admits_a_compute_call() {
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
    let query = p::engine_query_client::EngineQueryClient::new(channel);
    let mut request = search();
    request.query = Some(text("session token"));
    request.budget.as_mut().unwrap().deadline_ms = 30_000;
    let release = hold_slot(&node.ranking).await;
    let waiting = tokio::spawn({
        let (query, request) = (query.clone(), request.clone());
        async move {
            query
                .clone()
                .module_statistics(support::request(
                    statistics_request(&request),
                    Duration::from_secs(30),
                ))
                .await
        }
    });
    activity(&node.ranking, 1, 1).await;
    let refused = query
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(30),
        ))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::ResourceExhausted);
    let refused = query
        .clone()
        .rank_modules(support::request(
            rank_request(&request, vec![]),
            Duration::from_secs(30),
        ))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::ResourceExhausted);
    // Compute admission refuses with the same status once it is full.
    let compute = hold_compute_slot(&node).await;
    let mut queued = query.clone();
    let queued = tokio::spawn({
        let request = request.clone();
        async move {
            queued
                .search(support::request(request, Duration::from_secs(30)))
                .await
        }
    });
    activity(&node.compute, 1, 1).await;
    let full = query
        .clone()
        .search(support::request(request.clone(), Duration::from_secs(30)))
        .await
        .unwrap_err();
    assert_eq!(
        (full.code(), full.message()),
        (refused.code(), refused.message())
    );
    compute.await;
    // The queued search is admitted and answers while the lane stays full: this node does not
    // hold the pinned build.
    let searched = queued.await.unwrap().unwrap().into_inner();
    assert!(
        matches!(
            searched.result,
            Some(p::search_response::Result::MissingBuilds(_))
        ),
        "{searched:?}"
    );
    let searched = query
        .clone()
        .search(support::request(request.clone(), Duration::from_secs(30)))
        .await
        .unwrap()
        .into_inner();
    assert!(
        matches!(
            searched.result,
            Some(p::search_response::Result::MissingBuilds(_))
        ),
        "{searched:?}"
    );
    assert_eq!(node.ranking.activity(), (1, 1));
    release.await;
    let answered = waiting.await.unwrap().unwrap().into_inner();
    assert!(
        matches!(
            answered.result,
            Some(p::module_statistics_response::Result::MissingBuilds(_))
        ),
        "{answered:?}"
    );
    assert_eq!(node.ranking.activity(), (0, 0));
    stop.cancel();
    server.await.unwrap().unwrap();
}

/// Ranking calls that wait for the ranking slot get it in the order they arrived. On one runtime
/// thread a call has queued for the slot once it holds its admission permit.
#[tokio::test]
async fn waiting_ranking_calls_get_the_slot_in_arrival_order() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.compute_slots = 1;
    config.compute_queue = 3;
    let node = Node::open(config, Default::default()).unwrap();
    let release = hold_slot(&node.ranking).await;
    let order = Arc::new(Mutex::new(vec![]));
    let mut calls = vec![];
    for call in 0..3 {
        let (ranking, order) = (node.ranking.clone(), order.clone());
        let until = Instant::now() + Duration::from_secs(30);
        calls.push(tokio::spawn(async move {
            ranking
                .run(until, until, move |_| {
                    order.lock().unwrap().push(call);
                    Ok(())
                })
                .await
        }));
        activity(&node.ranking, 1, call + 1).await;
    }
    release.await;
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(*order.lock().unwrap(), [0, 1, 2]);
}

/// The rounds report the wait for a ranking slot and their run time, and one that waits past its
/// step deadline leaves the lane then, as a compute call leaves the compute queue.
#[tokio::test(flavor = "multi_thread")]
async fn ranking_calls_report_queue_and_compute_time_and_leave_the_lane_at_their_step_deadline() {
    let root = tempfile::tempdir().unwrap();
    let (node, client, pins, shutdown) = ranking_node(root.path(), 1).await;
    let request = ranked_search(&pins);
    let (part, _) = statistics(&client, &request).await;
    // A call that waited for the ranking slot reports its wait. Its run time may round down to
    // zero microseconds; with the wait it fits in the time the call took.
    let release = hold_slot(&node.ranking).await;
    let sent = Instant::now();
    let waiting = tokio::spawn({
        let (client, request) = (client.clone(), request.clone());
        async move { statistics(&client, &request).await }
    });
    activity(&node.ranking, 1, 1).await;
    release.await;
    let (_, execution) = waiting.await.unwrap();
    let took = sent.elapsed().as_micros() as u64;
    assert!(
        execution.queue_us > 0 && execution.queue_us + execution.compute_us <= took,
        "{execution:?} {took}"
    );
    let release = hold_slot(&node.ranking).await;
    let sent = Instant::now();
    let waiting = tokio::spawn({
        let (client, request, part) = (client.clone(), request.clone(), part.clone());
        async move { candidates(&client, &request, vec![part]).await }
    });
    activity(&node.ranking, 1, 1).await;
    release.await;
    let (_, execution) = waiting.await.unwrap();
    let took = sent.elapsed().as_micros() as u64;
    assert!(
        execution.queue_us > 0 && execution.queue_us + execution.compute_us <= took,
        "{execution:?} {took}"
    );
    // The call deadline is 30 seconds away: the step deadline ends the wait.
    let mut expiring = request.clone();
    expiring.budget.as_mut().unwrap().deadline_ms = 1;
    for kind in ["statistics", "rank"] {
        let release = hold_slot(&node.ranking).await;
        let call = async {
            if kind == "statistics" {
                client
                    .clone()
                    .module_statistics(support::request(
                        statistics_request(&expiring),
                        Duration::from_secs(30),
                    ))
                    .await
                    .map(drop)
            } else {
                client
                    .clone()
                    .rank_modules(support::request(
                        rank_request(&expiring, vec![part.clone()]),
                        Duration::from_secs(30),
                    ))
                    .await
                    .map(drop)
            }
        };
        let answer = tokio::time::timeout(Duration::from_secs(10), call).await;
        let activity = node.ranking.activity();
        // The holder is released before the checks, so a wait that the step deadline does not
        // end fails the test instead of holding the slot.
        release.await;
        let status = answer
            .unwrap_or_else(|_| panic!("the step deadline ends the wait of the {kind} call"))
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::DeadlineExceeded, "{kind}");
        assert_eq!(status.message(), "compute queue deadline", "{kind}");
        assert_eq!(activity, (1, 0), "{kind}");
    }
    shutdown.await;
}

/// The drain waits for a running ranking call, and the lane refuses new ones once it starts, as
/// compute admission refuses searches.
#[tokio::test(flavor = "multi_thread")]
async fn drain_waits_for_a_running_ranking_call_and_refuses_new_ones() {
    let root = tempfile::tempdir().unwrap();
    let node = Node::open(node_config(root.path()), Default::default()).unwrap();
    assign(&node, snapshot(&node.identity, 1, None))
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let query = p::engine_query_client::EngineQueryClient::new(channel);
    let mut request = search();
    request.query = Some(text("session token"));
    // A ranking call admitted before the drain runs on its ranking slot.
    let gate = Arc::new(std::sync::Barrier::new(2));
    let (entered, running) = tokio::sync::oneshot::channel();
    let call = tokio::spawn({
        let (ranking, gate) = (node.ranking.clone(), gate.clone());
        let until = Instant::now() + Duration::from_secs(30);
        async move {
            ranking
                .run(until, until, move |_| {
                    entered.send(()).unwrap();
                    gate.wait();
                    Ok("answered")
                })
                .await
        }
    });
    running.await.unwrap();
    let draining = tokio::spawn({
        let node = node.clone();
        async move { node.drain().await }
    });
    // Once the drain has closed both lanes, new calls are refused.
    closed(&node.ranking).await;
    closed(&node.compute).await;
    let refused = query
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(5),
        ))
        .await
        .unwrap_err();
    let rank = query
        .clone()
        .rank_modules(support::request(
            rank_request(&request, vec![]),
            Duration::from_secs(5),
        ))
        .await
        .unwrap_err();
    let searched = query
        .clone()
        .search(support::request(request.clone(), Duration::from_secs(5)))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::ResourceExhausted);
    for status in [&rank, &searched] {
        assert_eq!(
            (status.code(), status.message()),
            (refused.code(), refused.message())
        );
    }
    assert!(!draining.is_finished());
    assert_eq!(node.ranking.activity(), (1, 0));
    // The running call completes, and the drain ends after it.
    tokio::task::spawn_blocking(move || gate.wait())
        .await
        .unwrap();
    assert_eq!(call.await.unwrap().unwrap(), "answered");
    tokio::time::timeout(Duration::from_secs(10), draining)
        .await
        .unwrap()
        .unwrap();
    stop.cancel();
    server.await.unwrap().unwrap();
}
