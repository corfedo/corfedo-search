#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, path::Path, sync::Arc, sync::atomic::Ordering, time::Duration};
use support::*;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

/// The control session of a search node with Control at `endpoint`.
struct Session {
    stop: CancellationToken,
    run: tokio::task::JoinHandle<anyhow::Result<()>>,
}

fn session(root: &Path, endpoint: String) -> Session {
    let mut config = node_config(root);
    config.common.platform_endpoint = endpoint;
    let platform = support::platform(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let store = Arc::new(LocalFs::new("local", &root.join("objects")).unwrap());
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node,
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    Session { stop, run }
}

impl Session {
    async fn stopped(self) {
        self.stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), self.run)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

/// An accepted registration that sets the interval before the session's next heartbeat. Heartbeat answers set the
/// platform's own, short interval.
fn accepted(heartbeat_interval_ms: u32) -> p::RegisterNodeResponse {
    p::RegisterNodeResponse {
        selection: Some(p::EngineCompatibilitySelection {
            protocol_version: 1,
            artifact_format: 1,
        }),
        decision: p::LifecycleDecision::Accepted as i32,
        heartbeat_interval_ms,
        ..Default::default()
    }
}

async fn registration(events: &mut UnboundedReceiver<Event>) -> p::RegisterNodeRequest {
    match event(events, |e| matches!(e, Event::Register(_))).await {
        Event::Register(r) => r,
        _ => unreachable!(),
    }
}

async fn heartbeat(events: &mut UnboundedReceiver<Event>) -> p::HeartbeatRequest {
    match event(events, |e| matches!(e, Event::Heartbeat(_))).await {
        Event::Heartbeat(h) => h,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn the_first_heartbeat_follows_registration_at_once_with_the_incarnation_and_next_sequence() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    // A heartbeat that waited this interval would arrive after the event watchdog.
    let interval = Duration::from_secs(60);
    *fake.registration_override.lock().unwrap() = Some(accepted(interval.as_millis() as u32));
    let node = session(root.path(), endpoint);

    let registered = registration(&mut events).await;
    let asked = tokio::time::Instant::now();
    let first = heartbeat(&mut events).await;
    assert!(asked.elapsed() < interval / 2, "{:?}", asked.elapsed());
    assert_eq!(first.sequence, 1);
    assert_eq!(first.node, registered.node);

    // Control answers one of the following heartbeats with `Reregister`.
    fake.lifecycle_decision
        .store(p::LifecycleDecision::Reregister as i32, Ordering::SeqCst);
    let mut sequence = first.sequence;
    let again = loop {
        match event(&mut events, |e| {
            matches!(e, Event::Heartbeat(_) | Event::Register(_))
        })
        .await
        {
            Event::Heartbeat(h) => {
                assert_eq!(h.sequence, sequence + 1);
                sequence = h.sequence;
            }
            Event::Register(r) => break r,
            _ => unreachable!(),
        }
    };
    let asked = tokio::time::Instant::now();
    assert_eq!(again.node, registered.node, "the incarnation is kept");
    let next = heartbeat(&mut events).await;
    assert!(asked.elapsed() < interval / 2, "{:?}", asked.elapsed());
    assert_eq!(next.sequence, sequence + 1);
    assert_eq!(next.node, registered.node);

    node.stopped().await;
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn the_first_heartbeat_waits_an_interval_after_a_session_without_an_accepted_heartbeat() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let interval = Duration::from_millis(500);
    *fake.registration_override.lock().unwrap() = Some(accepted(interval.as_millis() as u32));
    // Control answers the first heartbeat with `Reregister`.
    fake.lifecycle_decision
        .store(p::LifecycleDecision::Reregister as i32, Ordering::SeqCst);
    let node = session(root.path(), endpoint);

    registration(&mut events).await;
    assert_eq!(heartbeat(&mut events).await.sequence, 1);
    registration(&mut events).await;
    let asked = tokio::time::Instant::now();
    assert_eq!(heartbeat(&mut events).await.sequence, 2);
    assert!(asked.elapsed() >= interval / 2, "{:?}", asked.elapsed());

    node.stopped().await;
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn a_stop_requested_during_a_registration_is_announced_without_a_heartbeat() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.block_registration.store(true, Ordering::SeqCst);
    let node = session(root.path(), endpoint);

    registration(&mut events).await;
    node.stop.cancel();
    // Control accepts the registration after the stop was requested.
    fake.registration_gate.add_permits(1);
    node.stopped().await;
    let mut announced = 0;
    while let Ok(event) = events.try_recv() {
        match event {
            Event::Stop(_) => announced += 1,
            Event::Heartbeat(h) => panic!("a heartbeat after the stop was requested: {h:?}"),
            _ => {}
        }
    }
    assert_eq!(announced, 1);

    server_stop.cancel();
    server.await.unwrap();
}
