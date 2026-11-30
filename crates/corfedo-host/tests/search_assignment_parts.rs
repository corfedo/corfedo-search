//! A set whose parts break the placement rule or their order is refused as invalid, and the node
//! keeps reading the stream for the next set.
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, sync::Arc};
use support::*;
use tokio_util::sync::CancellationToken;

async fn report(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
    done: impl Fn(&p::ReportReadinessRequest) -> bool,
) -> p::ReportReadinessRequest {
    loop {
        if let Event::Ready(r) = event(events, |e| matches!(e, Event::Ready(_))).await
            && done(&r)
        {
            return r;
        }
    }
}

#[tokio::test]
async fn a_broken_set_is_refused_and_the_next_set_is_applied() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    let platform = support::platform(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    *fake.desired.lock().unwrap() = snapshot(&node.identity, 1, None);
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    report(&mut events, |r| r.snapshot_revision == 1).await;
    // Part 1 of a two-part set arrives without part 0.
    let mut broken = corfedo_protocol::parts::pack(snapshot(&node.identity, 2, None));
    broken[0].part = 1;
    broken[0].part_count = 2;
    fake.publish_parts(broken).await;
    let refused = report(&mut events, |r| r.refusal.is_some()).await;
    assert_eq!(refused.snapshot_revision, 1);
    let refusal = refused.refusal.unwrap();
    assert_eq!(refusal.snapshot_revision, 2);
    assert_eq!(refusal.diagnostic.unwrap().code, "invalid-assignment");
    fake.publish(snapshot(&node.identity, 3, None)).await;
    let accepted = report(&mut events, |r| r.snapshot_revision == 3).await;
    assert!(accepted.refusal.is_none());
    stop.cancel();
    run.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn a_failed_readiness_report_is_not_attested_and_is_sent_again() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    let platform = support::platform(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    *fake.desired.lock().unwrap() = snapshot(&node.identity, 1, None);
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    report(&mut events, |r| r.snapshot_revision == 1).await;
    *fake.readiness_failure.lock().unwrap() =
        Some(tonic::Status::unavailable("control restarting"));
    fake.publish(snapshot(&node.identity, 2, None)).await;
    event(
        &mut events,
        |e| matches!(e, Event::ReadyFailed(r) if r.snapshot_revision == 2),
    )
    .await;
    // Until the report is sent again, heartbeats attest no accepted report.
    loop {
        match event(&mut events, |e| {
            matches!(e, Event::Heartbeat(_) | Event::Ready(_))
        })
        .await
        {
            Event::Heartbeat(h) => assert_eq!(h.readiness_generation, 0),
            Event::Ready(r) => {
                assert_eq!(r.snapshot_revision, 2);
                break;
            }
            _ => unreachable!(),
        }
    }
    assert!(fake.readiness_parts.lock().unwrap().iter().all(|&n| n == 1));
    stop.cancel();
    run.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}
