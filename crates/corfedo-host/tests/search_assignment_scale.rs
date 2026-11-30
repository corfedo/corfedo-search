//! A node at E1 scale through the test Control: 13,000 shards over 10,000 repositories arrive in
//! parts, a changed shard is applied, and a reopened node keeps the same authority. Under churn,
//! a node with 16,384 entries keeps its readiness current at one and two set changes per second.
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::{ArtifactReference, Partition};
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use prost::Message;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use support::*;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

const REPOSITORIES: u64 = 10_000;
/// Repositories whose build has two partitions; the others have one.
const SPLIT: u64 = 3_000;

/// The repositories' shards.
fn references() -> Vec<ArtifactReference> {
    let mut shards = vec![];
    for repository in 1..=REPOSITORIES {
        let count = if repository <= SPLIT { 2 } else { 1 };
        for ordinal in 0..count {
            shards.push(synthetic_reference(
                repository,
                repository.into(),
                Partition::new(ordinal, count).unwrap(),
            ));
        }
    }
    shards
}

fn set(node: &Node, revision: u64, shards: &[ArtifactReference]) -> p::AssignmentSnapshot {
    p::AssignmentSnapshot {
        node: Some((&node.identity).into()),
        snapshot_revision: revision,
        search: shards
            .iter()
            .map(|a| p::SearchPlacement {
                artifact: Some(a.into()),
                assignment_revision: 40,
            })
            .collect(),
    }
}

fn open(root: &Path, endpoint: &str) -> (Arc<Node>, Arc<GateStorage>) {
    let mut config = node_config(root);
    config.common.platform_endpoint = endpoint.into();
    config.common.rpc_timeout_ms = 10_000;
    config.max_assignments = 16_384;
    let local = Arc::new(LocalFs::new("local", &root.join("objects")).unwrap());
    // Loads wait at the gate, so readiness stays stable while the sets are checked.
    let (gate, _) = GateStorage::new(local, None);
    gate.downloads
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), gate.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    (node, gate)
}

/// The confirmed report of `revision`.
async fn confirmed(
    events: &mut UnboundedReceiver<Event>,
    revision: u64,
) -> p::ReportReadinessRequest {
    loop {
        if let Event::Ready(r) = event(events, |e| matches!(e, Event::Ready(_))).await
            && r.snapshot_revision == revision
            && !r.artifacts.is_empty()
        {
            assert!(r.refusal.is_none(), "{:?}", r.refusal);
            return r;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_at_e1_scale_assembles_parts_and_reopens() {
    let root = tempfile::tempdir().unwrap();
    let shards = references();
    assert_eq!(shards.len(), 13_000);
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (node, gate) = open(root.path(), &endpoint);
    let first = set(&node, 41, &shards);
    let parts = corfedo_protocol::parts::pack(first.clone()).len();
    let set_bytes = first.encoded_len();
    *fake.desired.lock().unwrap() = first;
    let platform = support::platform(
        &node.config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let stop = CancellationToken::new();
    let started = Instant::now();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    let report = confirmed(&mut events, 41).await;
    let applied = started.elapsed();
    assert_eq!(parts, 5);
    assert_eq!(report.artifacts.len(), 13_000);
    let readiness_parts = *fake.readiness_parts.lock().unwrap().last().unwrap();
    println!(
        "set {set_bytes} B in {parts} parts, readiness {} B in {readiness_parts} part(s), \
         applied after {applied:?}",
        report.encoded_len(),
    );

    // A changed shard.
    let mut changed = shards.clone();
    changed[0] = synthetic_reference(1, 1_000_000, Partition::new(0, 2).unwrap());
    changed[1] = synthetic_reference(1, 1_000_000, Partition::new(1, 2).unwrap());
    let mut second = set(&node, 42, &changed);
    for shard in &mut second.search[..2] {
        shard.assignment_revision = 42;
    }
    fake.publish(second.clone()).await;
    let report = confirmed(&mut events, 42).await;
    assert_eq!(report.artifacts.len(), 13_000);
    gate.gate.add_permits(1_000_000);
    stop.cancel();
    run.await.unwrap().unwrap();
    drop(node);

    // The reopened node holds the same authority and confirms it.
    let (node, gate) = open(root.path(), &endpoint);
    assert_eq!(node.readiness().snapshot_revision, 42);
    *fake.desired.lock().unwrap() = set(&node, 42, &changed);
    {
        let mut desired = fake.desired.lock().unwrap();
        for shard in &mut desired.search[..2] {
            shard.assignment_revision = 42;
        }
    }
    let platform = support::platform(
        &node.config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    let report = confirmed(&mut events, 42).await;
    assert_eq!(report.artifacts.len(), 13_000);
    gate.gate.add_permits(1_000_000);
    stop.cancel();
    run.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

/// The E1 churn measurement: 16,384 shards, with heartbeats every 5 s as Control sends them, while Control changes one shard one and then two
/// times per second for `CORFEDO_E1_CHURN_SECONDS` (default 60) each. Heartbeats must renew
/// readiness with a non-zero generation, and accepted reports must follow each other within 30 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "E1 churn measurement, two minutes by default; run with --ignored"]
async fn readiness_stays_current_at_one_and_two_set_changes_per_second() {
    let seconds: u64 = std::env::var("CORFEDO_E1_CHURN_SECONDS")
        .map(|s| s.parse().unwrap())
        .unwrap_or(60);
    let root = tempfile::tempdir().unwrap();
    let shard = |repository: u64, build: u128| {
        synthetic_reference(repository, build, Partition::new(0, 1).unwrap())
    };
    let shards: Vec<_> = (1..=16_384).map(|r| shard(r, r.into())).collect();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.heartbeat_interval_ms
        .store(5_000, std::sync::atomic::Ordering::SeqCst);
    let (node, gate) = open(root.path(), &endpoint);
    let mut current = set(&node, 41, &shards);
    assert_eq!(current.search.len(), 16_384);
    *fake.desired.lock().unwrap() = current.clone();
    let platform = support::platform(
        &node.config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
    let stop = CancellationToken::new();
    let run = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    confirmed(&mut events, 41).await;
    let mut build = 1_000_000u128;
    for rate in [1u32, 2] {
        let mut tick = tokio::time::interval(Duration::from_secs(1) / rate);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let started = Instant::now();
        let deadline = started + Duration::from_secs(seconds);
        let (mut accepted, mut last, mut gap) = (0, started, Duration::ZERO);
        let (mut heartbeats, mut renewed, mut lag) = (0, 0, 0);
        while Instant::now() < deadline {
            tokio::select! {
                _ = tick.tick() => {
                    // A new build of one repository, placed at the bumped revision.
                    current.snapshot_revision += 1;
                    build += 1;
                    let i = (build % current.search.len() as u128) as usize;
                    let repository = i as u64 + 1;
                    current.search[i] = p::SearchPlacement {
                        artifact: Some((&shard(repository, build)).into()),
                        assignment_revision: current.snapshot_revision,
                    };
                    fake.publish(current.clone()).await;
                }
                event = events.recv() => match event.unwrap() {
                    Event::Ready(r) => {
                        assert!(r.refusal.is_none(), "{:?}", r.refusal);
                        accepted += 1;
                        gap = gap.max(last.elapsed());
                        last = Instant::now();
                        lag = lag.max(current.snapshot_revision - r.snapshot_revision);
                    }
                    Event::Heartbeat(h) => {
                        heartbeats += 1;
                        renewed += usize::from(h.readiness_generation != 0);
                    }
                    _ => {}
                },
            }
        }
        gap = gap.max(last.elapsed());
        println!(
            "{rate} change(s)/s for {seconds} s: {accepted} accepted reports, largest gap \
             {gap:?}, largest revision lag {lag}, {renewed} of {heartbeats} heartbeats renewed"
        );
        assert!(renewed > 0, "no heartbeat renewed readiness at {rate}/s");
        assert!(gap <= Duration::from_secs(30), "gap {gap:?} at {rate}/s");
    }
    gate.gate.add_permits(1_000_000);
    stop.cancel();
    run.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}
