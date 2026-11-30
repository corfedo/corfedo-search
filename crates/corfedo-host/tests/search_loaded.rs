#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_indexer::BuildOutput;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::SearchConfig;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::*;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

/// Whether `corfedo-engine ready`, with `--loaded` when `loaded`, succeeds for the process whose
/// runtime directory is `data_dir`, and the `loaded` value of the report it prints.
async fn probe(data_dir: &Path, loaded: bool) -> (bool, bool) {
    let mut command = engine(
        env!("CARGO_BIN_EXE_corfedo-engine"),
        "ready",
        [("CORFEDO_DATA_DIR".into(), data_dir.display().to_string())],
    );
    if loaded {
        command.arg("--loaded");
    }
    let output = tokio::process::Command::from(command)
        .output()
        .await
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    (output.status.success(), report["loaded"].as_bool().unwrap())
}

async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("{what}"));
}

/// Waits until Control accepted a readiness report that `matches` and the node knows it: a
/// heartbeat carries a report's generation only after the node handled the report's answer.
async fn reported(
    events: &mut UnboundedReceiver<Event>,
    matches: impl Fn(&p::ReportReadinessRequest) -> bool,
) {
    event(events, |e| matches!(e, Event::Ready(r) if matches(r))).await;
    event(
        events,
        |e| matches!(e, Event::Heartbeat(h) if h.readiness_generation != 0),
    )
    .await;
}

fn loading(report: &p::ReportReadinessRequest) -> bool {
    report
        .artifacts
        .iter()
        .any(|a| a.state == p::PlacementState::Loading as i32)
}

fn shards(output: &BuildOutput) -> Vec<&ArtifactReference> {
    output
        .artifacts
        .iter()
        .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
        .map(|(a, _)| a)
        .collect()
}

/// A search node under a controlled platform that assigns it `first`; a snapshot at revision 0 is
/// not sent.
struct Controlled {
    fake: FakePlatform,
    events: UnboundedReceiver<Event>,
    node: Arc<Node>,
    data_dir: std::path::PathBuf,
    stop: CancellationToken,
    run: tokio::task::JoinHandle<anyhow::Result<()>>,
    server_stop: CancellationToken,
    server: tokio::task::JoinHandle<()>,
}

async fn controlled(
    mut config: SearchConfig,
    store: Arc<dyn ArtifactStorage>,
    first: impl FnOnce(&NodeIdentity) -> p::AssignmentSnapshot,
) -> Controlled {
    let (fake, endpoint, events, server_stop, server) = FakePlatform::spawn().await;
    config.common.platform_endpoint = endpoint;
    let data_dir = config.common.data_dir.clone();
    let platform = platform(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let node = Node::open(config, BTreeMap::from([("local".into(), store)])).unwrap();
    *fake.desired.lock().unwrap() = first(&node.identity);
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    Controlled {
        fake,
        events,
        node,
        data_dir,
        stop,
        run,
        server_stop,
        server,
    }
}

impl Controlled {
    async fn loaded(&self) {
        eventually("the node is loaded", || self.node.readiness.loaded()).await;
        assert_eq!(probe(&self.data_dir, true).await, (true, true));
    }

    /// Stops the node and the platform; returns the node, whose process state ends when it is
    /// dropped.
    async fn stopped(self) -> Arc<Node> {
        self.stop.cancel();
        self.run.await.unwrap().unwrap();
        self.server_stop.cancel();
        self.server.await.unwrap();
        self.node
    }
}

#[tokio::test]
async fn loaded_follows_the_loads_of_the_first_snapshot_and_then_stays() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let first = build(root.path(), 301, &[("a.rs", "pub fn alpha() {}")], 4096);
    let later = build_repository(root.path(), 302, 43, &[("b.rs", "pub fn beta() {}")], 4096);
    upload(local.as_ref(), &first).await;
    upload(local.as_ref(), &later).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let mut node = controlled(node_config(root.path()), store.clone(), |_| {
        Default::default()
    })
    .await;
    let identity = node.node.identity.clone();

    // Registered, and Control accepted a report, but no snapshot arrived yet.
    reported(&mut node.events, |r| r.snapshot_revision == 0).await;
    assert_eq!(probe(&node.data_dir, false).await, (true, false));
    assert_eq!(probe(&node.data_dir, true).await, (false, false));

    // The first snapshot's loads run.
    node.fake
        .publish(snapshot(&identity, 1, Some(&first)))
        .await;
    entered.recv().await.unwrap();
    reported(&mut node.events, loading).await;
    assert_eq!(probe(&node.data_dir, false).await, (true, false));
    assert_eq!(probe(&node.data_dir, true).await, (false, false));

    // They ended and Control accepted the report that says so.
    store.gate.add_permits(shards(&first).len());
    node.loaded().await;

    // A later snapshot's loads do not change it.
    let mut placements: Vec<_> = shards(&first).into_iter().map(|a| (a, 1)).collect();
    placements.extend(shards(&later).into_iter().map(|a| (a, 2)));
    node.fake.publish(placed(&identity, 2, &placements)).await;
    for _ in 1..shards(&first).len() {
        entered.recv().await.unwrap();
    }
    entered.recv().await.unwrap();
    reported(&mut node.events, |r| r.snapshot_revision == 2 && loading(r)).await;
    assert_eq!(probe(&node.data_dir, true).await, (true, true));
    store.gate.add_permits(shards(&later).len());
    reported(&mut node.events, |r| {
        r.snapshot_revision == 2 && !loading(r)
    })
    .await;

    // Without a Control session the node is not ready, and it is still loaded when the session returns.
    *node.fake.control_failure.lock().unwrap() = Some(tonic::Status::unavailable("controlled"));
    eventually("the session is lost", || {
        !node.node.readiness.report().registered
    })
    .await;
    assert_eq!(probe(&node.data_dir, false).await, (false, true));
    assert_eq!(probe(&node.data_dir, true).await, (false, true));
    *node.fake.control_failure.lock().unwrap() = None;
    eventually("the session returns", || {
        node.node.readiness.report().registered
    })
    .await;
    assert_eq!(probe(&node.data_dir, true).await, (true, true));
    node.stopped().await;
}

#[tokio::test]
async fn a_failed_first_load_has_ended() {
    let root = tempfile::tempdir().unwrap();
    // The build's objects are not in storage, so its loads fail.
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 311, &[("a.rs", "pub fn alpha() {}")], 4096);
    let node = controlled(node_config(root.path()), local, |identity| {
        snapshot(identity, 1, Some(&output))
    })
    .await;
    node.loaded().await;
    let report = node.node.readiness();
    assert!(!report.artifacts.is_empty());
    assert!(
        report
            .artifacts
            .iter()
            .all(|a| a.state == p::PlacementState::Failed as i32),
        "{report:?}"
    );
    node.stopped().await;
}

#[tokio::test]
async fn a_withdrawn_first_load_has_ended() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 321, &[("a.rs", "pub fn alpha() {}")], 4096);
    upload(local.as_ref(), &output).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let mut node = controlled(node_config(root.path()), store.clone(), |identity| {
        snapshot(identity, 1, Some(&output))
    })
    .await;
    let identity = node.node.identity.clone();
    entered.recv().await.unwrap();
    reported(&mut node.events, loading).await;
    assert_eq!(probe(&node.data_dir, true).await, (false, false));

    node.fake.publish(snapshot(&identity, 2, None)).await;
    node.loaded().await;
    store.gate.add_permits(shards(&output).len());
    node.stopped().await;
}

#[tokio::test]
async fn an_empty_first_snapshot_is_loaded_and_a_new_process_starts_not_loaded() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let node = controlled(config.clone(), local.clone(), |identity| {
        snapshot(identity, 1, None)
    })
    .await;
    node.loaded().await;
    let data_dir = node.data_dir.clone();
    drop(node.stopped().await);
    assert_eq!(
        probe(&data_dir, true).await,
        (false, true),
        "a stopped process is not ready"
    );

    // The new process holds the accepted snapshot on disk and waits for Control to send one.
    let mut node = controlled(config, local, |_| Default::default()).await;
    let identity = node.node.identity.clone();
    reported(&mut node.events, |r| r.snapshot_revision == 1).await;
    assert_eq!(probe(&node.data_dir, false).await, (true, false));
    assert_eq!(probe(&node.data_dir, true).await, (false, false));
    node.fake.publish(snapshot(&identity, 1, None)).await;
    node.loaded().await;
    node.stopped().await;
}

#[tokio::test]
async fn a_load_whose_build_cannot_become_ready_has_ended() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        331,
        &[("a.rs", "pub fn alpha() {}"), ("b.rs", "pub fn beta() {}")],
        300,
    );
    // One of the build's two shards is not in storage: its load fails, and the other shard is
    // installed but never ready.
    let (stored, path) = output
        .artifacts
        .iter()
        .find(|(a, _)| a.kind() == ArtifactKind::Shard)
        .unwrap();
    assert_eq!(shards(&output).len(), 2);
    local.publish(path, stored).await.unwrap();
    let node = controlled(node_config(root.path()), local, |identity| {
        snapshot(identity, 1, Some(&output))
    })
    .await;
    node.loaded().await;
    for shard in shards(&output) {
        let expected = if shard == stored {
            p::PlacementState::Loading
        } else {
            p::PlacementState::Failed
        };
        assert_eq!(placement_state(&node.node, shard).0, expected);
    }
    node.stopped().await;
}

#[tokio::test]
async fn a_report_control_did_not_apply_is_sent_again_once_per_heartbeat() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut node = controlled(node_config(root.path()), local, |_| Default::default()).await;
    let identity = node.node.identity.clone();
    reported(&mut node.events, |r| r.snapshot_revision == 0).await;

    // Control answers the report of the first snapshot without applying it.
    node.fake.unapplied_readiness.store(true, Ordering::SeqCst);
    node.fake.publish(snapshot(&identity, 1, None)).await;
    let first = |e: &Event| matches!(e, Event::Ready(r) if r.snapshot_revision == 1);
    event(&mut node.events, first).await;
    let (mut reports, mut heartbeats) = (0, 0);
    while reports < 6 {
        match event(&mut node.events, |e| {
            first(e) || matches!(e, Event::Heartbeat(_))
        })
        .await
        {
            Event::Heartbeat(_) => {
                heartbeats += 1;
                assert!(
                    heartbeats < 100,
                    "{reports} reports in {heartbeats} heartbeats"
                );
            }
            _ => reports += 1,
        }
    }
    // A heartbeat sends the report again; one more may already wait when an answer arrives.
    assert!(
        heartbeats >= 4,
        "{reports} reports in {heartbeats} heartbeats"
    );
    assert_eq!(probe(&node.data_dir, true).await, (false, false));

    node.fake.unapplied_readiness.store(false, Ordering::SeqCst);
    node.loaded().await;
    node.stopped().await;
}

/// The runtime directory of a previous process that ended ready and loaded, without publishing its end.
async fn left_ready_and_loaded(data_dir: &Path) {
    std::fs::create_dir_all(data_dir).unwrap();
    let previous = corfedo_runtime::readiness::Readiness::open(data_dir);
    previous.set_registered(true);
    previous.set_loaded();
    drop(previous);
    assert_eq!(probe(data_dir, true).await, (true, true));
}

#[tokio::test]
async fn a_process_that_fails_while_it_starts_has_published_that_it_is_not_ready() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let data_dir = config.common.data_dir.clone();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    left_ready_and_loaded(&data_dir).await;

    // The cache directory cannot be created, so the start fails at the cache.
    std::fs::write(data_dir.join("cache"), b"").unwrap();
    let stores: corfedo_runtime::storage::Stores =
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]);
    assert!(Node::open(config, stores).is_err());
    assert_eq!(probe(&data_dir, false).await, (false, false));
}

#[tokio::test]
async fn a_process_that_cannot_read_its_workload_certificate_has_published_that_it_is_not_ready() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    let data_dir = config.common.data_dir.clone();
    left_ready_and_loaded(&data_dir).await;

    // The first step after the runtime directory is taken fails.
    config.common.identity.certificate = root.path().join("absent.pem");
    let error = corfedo_host::search::process::run(config, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("absent.pem"), "{error:#}");
    assert_eq!(probe(&data_dir, false).await, (false, false));
}

#[tokio::test]
async fn a_second_process_in_a_runtime_directory_fails_on_its_lock_and_publishes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let data_dir = config.common.data_dir.clone();
    left_ready_and_loaded(&data_dir).await;
    // A running process holds the directory.
    let held = corfedo_runtime::durable::DirectoryLock::acquire(&data_dir).unwrap();

    let error = corfedo_host::search::process::run(config, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref(),
            Some(std::fs::TryLockError::WouldBlock)
        ),
        "{error:#}"
    );
    assert_eq!(probe(&data_dir, true).await, (true, true));
    drop(held);
}
