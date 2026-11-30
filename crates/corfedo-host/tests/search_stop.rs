#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_protocol::engine as p;
use corfedo_runtime::SearchConfig;
use std::{net::SocketAddr, sync::atomic::Ordering, time::Duration};
use support::*;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

/// A search node process with confirmed assignments and its controlled platform.
struct Running {
    fake: FakePlatform,
    events: UnboundedReceiver<Event>,
    address: SocketAddr,
    stop: CancellationToken,
    run: tokio::task::JoinHandle<anyhow::Result<()>>,
    server_stop: CancellationToken,
    server: tokio::task::JoinHandle<()>,
    _root: tempfile::TempDir,
}

/// Whether the node serves a Gateway's request on a new connection: a tree listing of a build
/// the node does not hold, answered with a stale pin.
async fn served(address: SocketAddr) -> Result<(), tonic::Status> {
    let uuid = |id: &str| uuid::Uuid::parse_str(id).unwrap().as_bytes().to_vec();
    p::engine_content_client::EngineContentClient::new(tls().channel(address))
        .list_tree(request(
            p::ListTreeRequest {
                scope: Some(p::ReadScope {
                    tenant_id: uuid(TENANT),
                    repository_ids: vec![1],
                }),
                build: Some(p::BuildPin {
                    repository_id: 1,
                    build: Some(p::BuildAttemptIdentity {
                        build_id: uuid(BUILD).into(),
                        attempt: 1,
                    }),
                }),
                page_size: 1,
                budget: Some(p::ExecutionBudget {
                    deadline_ms: 5_000,
                    max_work_units: 1_000,
                }),
                ..Default::default()
            },
            Duration::from_secs(5),
        ))
        .await
        .map(|_| ())
}

async fn start(configure: impl FnOnce(&mut SearchConfig)) -> Running {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.desired.lock().unwrap().snapshot_revision = 1;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = free.local_addr().unwrap();
    drop(free);
    config.listen = address;
    configure(&mut config);
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::process::run(config, stop.clone()));
    event(
        &mut events,
        |e| matches!(e, Event::Ready(r) if r.snapshot_revision == 1),
    )
    .await;
    served(address).await.expect("a running node serves");
    Running {
        fake,
        events,
        address,
        stop,
        run,
        server_stop,
        server,
        _root: root,
    }
}

impl Running {
    /// The process ends successfully and its listener is closed.
    async fn exited(self) {
        tokio::time::timeout(Duration::from_secs(30), self.run)
            .await
            .expect("the process ends")
            .unwrap()
            .unwrap();
        assert!(
            tokio::net::TcpStream::connect(self.address).await.is_err(),
            "the listener is closed"
        );
        self.fake.stop_gate.add_permits(1);
        self.server_stop.cancel();
        self.server.await.unwrap();
    }
}

#[tokio::test]
async fn control_learns_of_the_stop_while_the_listener_accepts_and_the_listener_closes_afterwards()
{
    let mut node = start(|_| {}).await;
    node.fake.block_stop.store(true, Ordering::SeqCst);
    node.stop.cancel();
    let announced = event(&mut node.events, |e| matches!(e, Event::Stop(_))).await;
    assert!(
        matches!(announced, Event::Stop(r) if r.node.as_ref().is_some_and(|n| n.node_id == tls::NODE_ID))
    );
    // Control has not answered yet: a Gateway that still routes to the node is served.
    for _ in 0..3 {
        served(node.address)
            .await
            .expect("a request on a new connection while Control handles the stop");
    }
    assert!(!node.run.is_finished());
    // The control session ended before the announcement.
    while let Ok(event) = node.events.try_recv() {
        assert!(
            !matches!(
                event,
                Event::Register(_) | Event::Heartbeat(_) | Event::Ready(_) | Event::Watch
            ),
            "{event:?}"
        );
    }
    node.fake.stop_gate.add_permits(1);
    node.exited().await;
}

#[tokio::test]
async fn the_node_exits_when_control_fails_the_stop() {
    let mut node = start(|_| {}).await;
    *node.fake.stop_failure.lock().unwrap() =
        Some(tonic::Status::unavailable("controlled failure"));
    node.stop.cancel();
    event(&mut node.events, |e| matches!(e, Event::Stop(_))).await;
    node.exited().await;
}

#[tokio::test]
async fn the_node_exits_when_control_refuses_the_stop() {
    let mut node = start(|_| {}).await;
    node.fake
        .stop_decision
        .store(p::LifecycleDecision::Fenced as i32, Ordering::SeqCst);
    node.stop.cancel();
    event(&mut node.events, |e| matches!(e, Event::Stop(_))).await;
    node.exited().await;
}

#[tokio::test]
async fn the_node_exits_after_the_request_timeout_when_control_does_not_answer_the_stop() {
    let mut node = start(|config| config.common.rpc_timeout_ms = 300).await;
    node.fake.block_stop.store(true, Ordering::SeqCst);
    node.stop.cancel();
    event(&mut node.events, |e| matches!(e, Event::Stop(_))).await;
    let asked = tokio::time::Instant::now();
    node.exited().await;
    let waited = asked.elapsed();
    assert!(
        (Duration::from_millis(200)..Duration::from_secs(10)).contains(&waited),
        "{waited:?}"
    );
}

#[tokio::test]
async fn the_node_exits_after_the_request_timeout_when_the_answer_to_the_stop_never_completes() {
    let node = start(|config| config.common.rpc_timeout_ms = 300).await;
    // Control sends response headers and then nothing.
    node.fake.silent_stop.store(true, Ordering::SeqCst);
    let asked = tokio::time::Instant::now();
    node.stop.cancel();
    node.exited().await;
    let waited = asked.elapsed();
    assert!(
        (Duration::from_millis(200)..Duration::from_secs(10)).contains(&waited),
        "{waited:?}"
    );
}

/// A node with an open health watch of each service stops: the watches end and the process exits.
async fn stopped_with_open_health_watches() {
    use tonic_health::pb::{HealthCheckRequest, health_check_response::ServingStatus};
    let node = start(|_| {}).await;
    let mut health =
        tonic_health::pb::health_client::HealthClient::new(tls().channel(node.address));
    let mut watches = vec![];
    for service in ["", p::engine_query_server::SERVICE_NAME] {
        let mut watch = health
            .watch(HealthCheckRequest {
                service: service.into(),
            })
            .await
            .unwrap()
            .into_inner();
        let status = watch.message().await.unwrap().expect("the current status");
        assert_eq!(status.status, ServingStatus::Serving as i32);
        watches.push(watch);
    }
    node.stop.cancel();
    for watch in &mut watches {
        let ended = tokio::time::timeout(Duration::from_secs(10), watch.message())
            .await
            .expect("the watch ends");
        assert!(matches!(ended, Ok(None)), "{ended:?}");
    }
    // The caller keeps its connection; the process does not wait for it.
    node.exited().await;
    drop(health);
}

/// After a stop the server polls its shutdown signal and the stream of accepted connections in a random order,
/// and it stops polling the signal once the stream ends. On one worker thread the task that accepts connections
/// runs before the server's, so in a share of the rounds the server polls the stream first; the rounds together
/// cover that order.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn open_health_watches_end_when_the_listener_closes() {
    for _ in 0..32 {
        stopped_with_open_health_watches().await;
    }
}
