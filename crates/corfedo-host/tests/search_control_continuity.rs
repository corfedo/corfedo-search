#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

struct ReconcileGate {
    enabled: Arc<AtomicBool>,
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ReconcileGate {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().name() == "corfedo_reconcile_prepare"
            && self.enabled.swap(false, Ordering::SeqCst)
            && let Some(sender) = self.entered.lock().unwrap().take()
        {
            let _ = sender.send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    }
}

#[tokio::test]
async fn heartbeat_survives_idle_expiring_watch_and_blocked_reconciliation() {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let enabled = Arc::new(AtomicBool::new(false));
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(ReconcileGate {
        enabled: enabled.clone(),
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(held),
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.heartbeat_interval_ms.store(100, Ordering::SeqCst);
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.rpc_timeout_ms = 50;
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
    // The first heartbeat and the opening of the watch reach Control in either order.
    let (mut sequence, mut watched) = (0, false);
    let opened = tokio::time::Instant::now() + Duration::from_secs(30);
    while !watched || sequence < 5 {
        assert!(tokio::time::Instant::now() < opened, "no assignment watch");
        match event(&mut events, |e| {
            matches!(e, Event::Watch | Event::Heartbeat(_))
        })
        .await
        {
            Event::Heartbeat(h) => {
                assert_eq!(h.sequence, sequence + 1);
                sequence = h.sequence;
            }
            _ => watched = true,
        }
    }
    assert_eq!(*fake.watch_deadlines.lock().unwrap(), vec![None]);
    fake.watch_expiry_ms.store(20, Ordering::SeqCst);
    fake.reconnect();
    for _ in 0..5 {
        let heartbeat = event(&mut events, |e| matches!(e, Event::Heartbeat(_))).await;
        if let Event::Heartbeat(h) = heartbeat {
            assert_eq!(h.sequence, sequence + 1);
            sequence = h.sequence;
        }
    }
    assert!(fake.watch_deadlines.lock().unwrap().len() > 5);
    assert!(
        fake.watch_deadlines
            .lock()
            .unwrap()
            .iter()
            .all(Option::is_none)
    );
    enabled.store(true, Ordering::SeqCst);
    fake.publish(snapshot(&node.identity, 2, None)).await;
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    // Publication holds node state while readiness sampling also waits for it.
    // Heartbeats must still reach the coordinator.
    for _ in 0..3 {
        let heartbeat = event(&mut events, |e| matches!(e, Event::Heartbeat(_))).await;
        if let Event::Heartbeat(h) = heartbeat {
            assert!(h.sequence > sequence);
            sequence = h.sequence;
        }
    }
    release.send(()).unwrap();
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn node_reregisters_after_control_connection_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, _, server) = FakePlatform::spawn().await;
    let address = endpoint.trim_start_matches("https://").to_owned();
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.rpc_timeout_ms = 200;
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
    event(&mut events, |e| matches!(e, Event::Watch)).await;
    // A TLS connection that Control drops surfaces as an h2 error without a gRPC status.
    fake.fail_watches(tonic::Status::unknown(
        "h2 protocol error: peer closed connection without sending TLS close_notify",
    ))
    .await;
    event(&mut events, |e| matches!(e, Event::Watch)).await;
    // Dropping the server task closes its connections without an orderly shutdown.
    server.abort();
    let _ = server.await;
    fake.reconnect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!run.is_finished(), "the node exited when Control went away");
    let (server_stop, server) = fake.serve(tokio::net::TcpListener::bind(&address).await.unwrap());
    while events.try_recv().is_ok() {}
    event(&mut events, |e| matches!(e, Event::Register(_))).await;
    event(&mut events, |e| matches!(e, Event::Watch)).await;
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn heartbeats_attest_the_accepted_readiness_until_it_changes() {
    use corfedo_protocol::engine as p;
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    let platform = support::platform(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 8, &[("a.rs", "pub fn alpha() {}")], 4096);
    upload(store.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    *fake.desired.lock().unwrap() = snapshot(&node.identity, 1, Some(&output));
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    // The fake platform numbers accepted reports 1, 2, …
    let mut reports = Vec::new();
    let ready = loop {
        match next(&mut events).await {
            Event::Ready(r) => reports.push(r),
            Event::Heartbeat(h)
                if h.readiness_generation == reports.len() as u64
                    && reports.last().is_some_and(|r| {
                        // The first report can precede the snapshot and list no placement.
                        !r.artifacts.is_empty()
                            && r.artifacts
                                .iter()
                                .all(|a| a.state == p::PlacementState::Ready as i32)
                    }) =>
            {
                break h.readiness_generation;
            }
            _ => {}
        }
    };
    // Unchanged readiness is attested by heartbeats, never resent.
    for _ in 0..5 {
        match next(&mut events).await {
            Event::Heartbeat(h) => assert_eq!(h.readiness_generation, ready),
            Event::Ready(r) => panic!("unchanged readiness was resent: {r:?}"),
            _ => {}
        }
    }
    fake.publish(snapshot(&node.identity, 2, None)).await;
    let changed = loop {
        if let Event::Ready(r) = next(&mut events).await {
            break r;
        }
    };
    assert_eq!(changed.snapshot_revision, 2);
    assert!(changed.artifacts.is_empty());
    loop {
        if let Event::Heartbeat(h) = next(&mut events).await
            && h.readiness_generation == ready + 1
        {
            break;
        }
    }
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Event {
    tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await
        .unwrap()
        .unwrap()
}
