#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
};
use support::*;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn unrelated_snapshots_preserve_running_load_and_inactive_partition() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.loads = 1;
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        101,
        &[("a.rs", "pub fn alpha() {}"), ("b.rs", "pub fn beta() {}")],
        300,
    );
    upload(local.as_ref(), &output).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let original = snapshot(&node.identity, 1, Some(&output));
    assert_eq!(original.search.len(), 2);
    assign(&node, original.clone()).await.unwrap();
    let first = entered.recv().await.unwrap();
    store.gate.add_permits(1);
    let second = entered.recv().await.unwrap();
    assert_ne!(first.id(), second.id());
    let prior = node.search().registry().snapshot(TENANT.parse().unwrap());
    let reader = prior.loaded_shard(first.id()).unwrap().reader.clone();
    assert!(prior.active().next().is_none());
    // Each set keeps the placements under a newer snapshot revision.
    for revision in 2..12 {
        let mut desired = original.clone();
        desired.snapshot_revision = revision;
        assign(&node, desired).await.unwrap();
        let view = node.search().registry().snapshot(TENANT.parse().unwrap());
        assert!(Arc::ptr_eq(
            &reader,
            &view.loaded_shard(first.id()).unwrap().reader
        ));
        assert_eq!(node.activity().1, 1);
        assert!(entered.try_recv().is_err());
        let r = node.readiness();
        assert_eq!((r.snapshot_revision, r.refusal.clone()), (revision, None));
    }
    store.gate.add_permits(1);
    let mut changed = node.subscribe();
    while !node
        .readiness()
        .artifacts
        .iter()
        .all(|a| a.state() == p::PlacementState::Ready)
    {
        tokio::time::timeout(std::time::Duration::from_secs(30), changed.changed())
            .await
            .expect("readiness watchdog")
            .unwrap();
    }
    assert!(entered.try_recv().is_err());
    let view = node.search().registry().snapshot(TENANT.parse().unwrap());
    assert!(Arc::ptr_eq(
        &reader,
        &view.active_build(&BuildPin::from(first.content())).unwrap()[0].reader
    ));
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn replacement_replay_removal_and_snapshot_lifetimes() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let first = build(root.path(), 1, &[("lib.rs", "pub fn first() {}")], 4096);
    let second = build(root.path(), 2, &[("lib.rs", "pub fn second() {}")], 4096);
    upload(store.as_ref(), &first).await;
    upload(store.as_ref(), &second).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let desired = snapshot(&node.identity, 1, Some(&first));
    assign(&node, desired.clone()).await.unwrap();
    ready(&node).await;
    let old = node.search().registry().snapshot(TENANT.parse().unwrap());
    assign(&node, desired.clone()).await.unwrap();
    let mut conflict = desired;
    conflict.search.clear();
    assign(&node, conflict).await.unwrap();
    assert_eq!(refused(&node), Some((1, "stale-assignment".into())));
    assign(&node, snapshot(&node.identity, 2, Some(&second)))
        .await
        .unwrap();
    ready(&node).await;
    assert_eq!(old.numeric_totals().0, 1);
    let report = node.readiness();
    assert!(
        report
            .artifacts
            .iter()
            .all(|a| a.assignment_revision == 2 && a.state == p::PlacementState::Ready as i32)
    );
    assign(&node, snapshot(&node.identity, 3, None))
        .await
        .unwrap();
    assert!(
        node.search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .active()
            .next()
            .is_none()
    );
    assign(&node, snapshot(&node.identity, 2, Some(&second)))
        .await
        .unwrap();
    assert_eq!(refused(&node), Some((2, "stale-assignment".into())));
    assert_eq!(node.readiness().snapshot_revision, 3);
    stop.cancel();
    scheduler.await.unwrap().unwrap();
    assert_eq!(old.numeric_totals().0, 1);
}

#[tokio::test]
async fn two_builds_of_one_repository_are_ready_together_and_unload_independently() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let first = build(root.path(), 5, &[("lib.rs", "pub fn first() {}")], 4096);
    let second = build(root.path(), 6, &[("lib.rs", "pub fn second() {}")], 4096);
    upload(store.as_ref(), &first).await;
    upload(store.as_ref(), &second).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let tenant = TENANT.parse().unwrap();
    let pins = [5, 6].map(|id| BuildPin::from(&content(id, &"a".repeat(40))));
    assign(&node, snapshot(&node.identity, 1, Some(&first)))
        .await
        .unwrap();
    ready(&node).await;
    let one = (
        node.memory_usage().classes[1],
        node.mapped_bytes(),
        node.activity().2,
    );
    // The second build joins at a newer assignment revision; the first keeps its own.
    let mut both = snapshot(&node.identity, 2, Some(&second));
    let kept = snapshot(&node.identity, 1, Some(&first)).search;
    both.search.extend(kept.iter().cloned());
    assign(&node, both.clone()).await.unwrap();
    ready(&node).await;
    // A later snapshot keeps both builds at their own assignment revisions.
    both.snapshot_revision = 3;
    assign(&node, both.clone()).await.unwrap();
    assert_eq!(node.readiness().artifacts.len(), both.search.len());
    let view = node.search().registry().snapshot(tenant);
    assert!(pins.iter().all(|pin| view.active_build(pin).is_some()));
    let retained = view.active_build(&pins[1]).unwrap()[0].reader.clone();
    drop(view);
    let two = (
        node.memory_usage().classes[1],
        node.mapped_bytes(),
        node.activity().2,
    );
    assert!(two.0 > one.0 && two.1 > one.1 && two.2 > one.2);
    let mut only_second = snapshot(&node.identity, 4, Some(&second));
    for placement in &mut only_second.search {
        placement.assignment_revision = 2;
    }
    assign(&node, only_second.clone()).await.unwrap();
    let view = node.search().registry().snapshot(tenant);
    assert!(view.active_build(&pins[0]).is_none());
    assert!(Arc::ptr_eq(
        &retained,
        &view.active_build(&pins[1]).unwrap()[0].reader
    ));
    drop(view);
    let report = node.readiness();
    assert_eq!(report.artifacts.len(), only_second.search.len());
    assert!(
        report
            .artifacts
            .iter()
            .all(|a| a.state == p::PlacementState::Ready as i32)
    );
    // A compaction in flight holds the snapshot it reads, with the first build's reader, until
    // it ends; the reader is released then.
    let released = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while node.memory_usage().classes[1] != one.0 || node.mapped_bytes() >= two.1 {
        assert!(tokio::time::Instant::now() < released, "release watchdog");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let evicted = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while node.activity().2 >= two.2 {
        assert!(tokio::time::Instant::now() < evicted, "eviction watchdog");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // A re-added build needs an assignment revision above the accepted snapshot's.
    let mut stale = only_second;
    stale.snapshot_revision = 5;
    stale.search.extend(kept);
    assign(&node, stale).await.unwrap();
    assert_eq!(refused(&node), Some((5, "stale-assignment".into())));
    assert_eq!(node.readiness().snapshot_revision, 4);
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn running_and_queued_replacement_cannot_publish_removed_authority() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.loads = 1;
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let first = build(
        root.path(),
        3,
        &[("a.rs", "pub fn a() {}"), ("b.rs", "pub fn b() {}")],
        300,
    );
    let second = build(root.path(), 4, &[("c.rs", "pub fn c() {}")], 4096);
    upload(local.as_ref(), &first).await;
    upload(local.as_ref(), &second).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&first)))
        .await
        .unwrap();
    entered.recv().await.unwrap();
    assign(&node, snapshot(&node.identity, 2, Some(&second)))
        .await
        .unwrap();
    assign(&node, snapshot(&node.identity, 3, None))
        .await
        .unwrap();
    store.gate.add_permits(1);
    assign(&node, snapshot(&node.identity, 4, Some(&second)))
        .await
        .unwrap();
    store.gate.add_permits(8);
    ready(&node).await;
    assert!(
        node.readiness()
            .artifacts
            .iter()
            .all(|a| a.assignment_revision == 4)
    );
    stop.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn recovery_requires_current_incarnation_and_durable_revision() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 5, &[("a.rs", "pub fn alpha() {}")], 4096);
    upload(store.as_ref(), &output).await;
    let stores = BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]);
    let node = Node::open(config.clone(), stores.clone()).unwrap();
    let identity = node.identity.clone();
    let stop = CancellationToken::new();
    let task = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&identity, 5, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    assign(&node, snapshot(&identity, 6, None)).await.unwrap();
    stop.cancel();
    task.await.unwrap().unwrap();
    drop(node);
    let recovered = Node::open(config, stores).unwrap();
    assert_ne!(identity, recovered.identity);
    assert!(recovered.readiness().artifacts.is_empty());
    assert!(
        recovered
            .search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .active()
            .next()
            .is_none()
    );
    assert!(
        assign(&recovered, snapshot(&identity, 7, Some(&output)))
            .await
            .is_err()
    );
    assign(&recovered, snapshot(&recovered.identity, 5, Some(&output)))
        .await
        .unwrap();
    assert_eq!(refused(&recovered), Some((5, "stale-assignment".into())));
    assign(&recovered, snapshot(&recovered.identity, 7, Some(&output)))
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(recovered.clone().run_scheduler(stop.clone()));
    ready(&recovered).await;
    stop.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn removal_while_transfer_runs_and_shutdown_joins() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 6, &[("a.rs", "pub fn alpha() {}")], 4096);
    upload(local.as_ref(), &output).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    assert_eq!(entered.recv().await.unwrap().kind(), ArtifactKind::Shard);
    assign(&node, snapshot(&node.identity, 2, None))
        .await
        .unwrap();
    stop.cancel();
    assert!(!task.is_finished());
    store.gate.add_permits(1);
    task.await.unwrap().unwrap();
    assert!(
        node.search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .active()
            .next()
            .is_none()
    );
    assert!(node.readiness().artifacts.is_empty());
}

#[tokio::test]
async fn full_partition_activation_and_readdition_during_grace() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        7,
        &[("a.rs", "pub fn alpha() {}"), ("b.rs", "pub fn beta() {}")],
        300,
    );
    assert!(
        output
            .artifacts
            .iter()
            .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
            .count()
            > 1
    );
    upload(local.as_ref(), &output).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    entered.recv().await.unwrap();
    entered.recv().await.unwrap();
    assert!(
        node.search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .active()
            .next()
            .is_none()
    );
    store.gate.add_permits(2);
    ready(&node).await;
    let held = node.search().registry().snapshot(TENANT.parse().unwrap());
    assign(&node, snapshot(&node.identity, 2, None))
        .await
        .unwrap();
    assign(&node, snapshot(&node.identity, 3, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    assert_eq!(held.numeric_totals().0, 2);
    assert_eq!(
        node.search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .numeric_totals()
            .0,
        2
    );
    stop.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn fake_platform_registration_readiness_reconnect_and_stop() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 8, &[("a.rs", "pub fn alpha() {}")], 4096);
    upload(store.as_ref(), &output).await;
    let platform = support::platform(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    );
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
    let registration = event(&mut events, |e| matches!(e, Event::Register(_))).await;
    assert!(matches!(registration,Event::Register(r) if r.node==Some((&node.identity).into())));
    event(&mut events, |e| {
        matches!(
            e,
            Event::Ready(r) if r
                .artifacts
                .iter()
                .any(|a| a.state == p::PlacementState::Ready as i32)
        )
    })
    .await;
    fake.reconnect();
    event(&mut events, |e| matches!(e, Event::Watch)).await;
    fake.lifecycle_decision
        .store(p::LifecycleDecision::Reregister as i32, Ordering::SeqCst);
    event(&mut events, |e| matches!(e, Event::Register(_))).await;
    event(&mut events, |e| matches!(e, Event::Watch)).await;
    stop.cancel();
    run.await.unwrap().unwrap();
    let announced = event(&mut events, |e| matches!(e, Event::Stop(_))).await;
    assert!(matches!(announced, Event::Stop(r) if r.node == Some((&node.identity).into())));
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn byte_reservations_bound_running_transfers_and_queued_work() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        55,
        &[("a.rs", "pub fn alpha() {}"), ("b.rs", "pub fn beta() {}")],
        300,
    );
    upload(local.as_ref(), &output).await;
    config.transfer_bytes = output
        .artifacts
        .iter()
        .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
        .map(|(a, _)| a.size_bytes())
        .max()
        .unwrap();
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    entered.recv().await.unwrap();
    assert_eq!(node.activity().1, 1);
    assert_eq!(node.activity().0, 1);
    assert!(entered.try_recv().is_err());
    store.gate.add_permits(2);
    ready(&node).await;
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn failed_load_retries_do_not_resurrect_removed_assignments() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 56, &[("a.rs", "pub fn alpha() {}")], 4096);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let mut changed = node.subscribe();
    loop {
        if node.readiness().artifacts[0].state == p::PlacementState::Failed as i32 {
            break;
        }
        tokio::time::timeout(std::time::Duration::from_secs(30), changed.changed())
            .await
            .unwrap()
            .unwrap();
    }
    assign(&node, snapshot(&node.identity, 2, None))
        .await
        .unwrap();
    assert!(node.readiness().artifacts.is_empty());
    stop.cancel();
    run.await.unwrap().unwrap();
    assert!(
        node.search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .active()
            .next()
            .is_none()
    );
}

/// The refused snapshot revision and diagnostic code the node reports.
fn refused(node: &Node) -> Option<(u64, String)> {
    node.readiness()
        .refusal
        .map(|r| (r.snapshot_revision, r.diagnostic.unwrap().code))
}

/// Shard bytes of a build, which the cache holds once its replaced builds are evicted.
fn shard_bytes(output: &corfedo_indexer::BuildOutput) -> u64 {
    output
        .artifacts
        .iter()
        .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
        .map(|(a, _)| a.size_bytes())
        .sum()
}

async fn cached_only(node: &Node, bytes: u64) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while node.activity().2 != bytes {
        assert!(tokio::time::Instant::now() < deadline, "eviction watchdog");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn replaced_builds_leave_the_authority_and_restart_keeps_the_accepted_revision() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.max_assignments = 4;
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut builds = vec![];
    for id in 1..=8u128 {
        let output = build(
            root.path(),
            100 + id,
            &[("lib.rs", &format!("pub fn f{id}() {{}}"))],
            4096,
        );
        assert_eq!(
            output
                .artifacts
                .iter()
                .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
                .count(),
            1
        );
        upload(store.as_ref(), &output).await;
        builds.push(output);
    }
    let stores = BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]);
    let node = Node::open(config.clone(), stores.clone()).unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    for (revision, output) in (1..).zip(&builds) {
        assign(&node, snapshot(&node.identity, revision, Some(output)))
            .await
            .unwrap();
        assert_eq!(refused(&node), None);
        ready(&node).await;
        cached_only(&node, shard_bytes(output)).await;
    }
    stop.cancel();
    scheduler.await.unwrap().unwrap();
    drop(node);
    // The reopened authority keeps the accepted snapshot revision, which still refuses an older
    // assignment.
    let node = Node::open(config, stores).unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let last = builds.len() as u64;
    assign(&node, snapshot(&node.identity, last, builds.last()))
        .await
        .unwrap();
    ready(&node).await;
    let mut older = snapshot(&node.identity, last + 1, Some(&builds[0]));
    for placement in &mut older.search {
        placement.assignment_revision = 1;
    }
    assign(&node, older).await.unwrap();
    assert_eq!(refused(&node), Some((last + 1, "stale-assignment".into())));
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_cached_identity_outlives_its_assignment_across_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    // The replaced build stays cached, and so keeps its identity, until after the restart.
    config.eviction_grace_ms = 300_000;
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let first = build(root.path(), 301, &[("lib.rs", "pub fn first() {}")], 4096);
    let second = build(root.path(), 302, &[("lib.rs", "pub fn second() {}")], 4096);
    upload(store.as_ref(), &first).await;
    upload(store.as_ref(), &second).await;
    let stores = BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]);
    let node = Node::open(config.clone(), stores.clone()).unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&first)))
        .await
        .unwrap();
    ready(&node).await;
    assign(&node, snapshot(&node.identity, 2, Some(&second)))
        .await
        .unwrap();
    ready(&node).await;
    stop.cancel();
    scheduler.await.unwrap().unwrap();
    drop(node);
    let node = Node::open(config, stores).unwrap();
    // The first build's artifact IDs with other bytes conflict with the identities the node still
    // holds: the set is accepted and each conflicting entry refused alone.
    let mut changed = snapshot(&node.identity, 3, Some(&first));
    for placement in &mut changed.search {
        placement.artifact.as_mut().unwrap().size_bytes += 1;
    }
    assign(&node, changed).await.unwrap();
    let r = node.readiness();
    assert_eq!((r.snapshot_revision, r.refusal.clone()), (3, None));
    assert!(
        entry_states(&r)
            .iter()
            .all(|e| *e == refused_entry("invalid-assignment"))
    );
    assign(&node, snapshot(&node.identity, 4, Some(&first)))
        .await
        .unwrap();
    let r = node.readiness();
    assert_eq!((r.snapshot_revision, r.refusal.clone()), (4, None));
    assert!(
        entry_states(&r)
            .iter()
            .all(|(state, code)| *state == p::PlacementState::Loading && code.is_none())
    );
}

#[tokio::test]
async fn a_refused_snapshot_keeps_serving_the_previous_assignment() {
    let root = tempfile::tempdir().unwrap();
    let mut config = node_config(root.path());
    config.max_assignments = 4;
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 7, &[("lib.rs", "pub fn kept() {}")], 4096);
    upload(store.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let accepted = snapshot(&node.identity, 1, Some(&output));
    assign(&node, accepted.clone()).await.unwrap();
    ready(&node).await;
    let mut oversized = accepted.clone();
    oversized.snapshot_revision = 2;
    for id in 1..=4u128 {
        let mut extra = accepted.search[0].clone();
        extra.artifact.as_mut().unwrap().artifact_id =
            uuid::Uuid::from_u128(id).as_bytes().to_vec();
        extra.assignment_revision = 2;
        oversized.search.push(extra);
    }
    assign(&node, oversized).await.unwrap();
    let report = node.readiness();
    assert_eq!(report.snapshot_revision, 1);
    let refusal = report.refusal.unwrap();
    assert_eq!(refusal.snapshot_revision, 2);
    assert_eq!(
        refusal.diagnostic.unwrap(),
        p::Diagnostic {
            code: "assignment-capacity".into(),
            message: "assignment exceeds the node's placement count".into(),
            path: None,
        }
    );
    assert!(
        report
            .artifacts
            .iter()
            .all(|a| a.state == p::PlacementState::Ready as i32)
    );
    node.ensure_serving().unwrap();
    let view = node.search().registry().snapshot(TENANT.parse().unwrap());
    assert!(
        view.active_build(&BuildPin::from(&content(7, &"a".repeat(40))))
            .is_some()
    );
    drop(view);
    let mut next = accepted;
    next.snapshot_revision = 3;
    assign(&node, next).await.unwrap();
    assert_eq!(refused(&node), None);
    assert_eq!(node.readiness().snapshot_revision, 3);
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_malformed_entry_is_refused_alone_and_the_rest_of_its_set_loads() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 501, &[("lib.rs", "pub fn kept() {}")], 4096);
    upload(store.as_ref(), &output).await;
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let mut set = snapshot(&node.identity, 1, Some(&output));
    let mut malformed = set.search[0].clone();
    malformed.artifact.as_mut().unwrap().artifact_id = vec![1; 3];
    set.search.push(malformed);
    assign(&node, set).await.unwrap();
    let mut changed = node.subscribe();
    let r = loop {
        let r = node.readiness();
        if r.artifacts
            .iter()
            .any(|a| a.state() == p::PlacementState::Ready)
        {
            break r;
        }
        tokio::time::timeout(std::time::Duration::from_secs(30), changed.changed())
            .await
            .expect("readiness watchdog")
            .unwrap();
    };
    assert_eq!(r.refusal, None);
    let states = entry_states(&r);
    // Entries are reported in artifact ID order: the malformed ID sorts first.
    assert_eq!(r.artifacts[0].artifact_id, vec![1; 3]);
    assert_eq!(
        states,
        [
            refused_entry("invalid-assignment"),
            (p::PlacementState::Ready, None),
        ]
    );
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_partition_refused_alone_refuses_the_other_partitions_of_its_build() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let split = build(
        root.path(),
        502,
        &[("a.rs", "pub fn alpha() {}"), ("b.rs", "pub fn beta() {}")],
        300,
    );
    let whole = build(root.path(), 503, &[("lib.rs", "pub fn whole() {}")], 4096);
    upload(store.as_ref(), &split).await;
    upload(store.as_ref(), &whole).await;
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let mut set = snapshot(&node.identity, 1, Some(&split));
    assert_eq!(set.search.len(), 2);
    let partitions = set.search.clone();
    // One partition names a backend the node does not have.
    set.search[0]
        .artifact
        .as_mut()
        .unwrap()
        .location
        .as_mut()
        .unwrap()
        .backend = "elsewhere".into();
    set.search
        .extend(snapshot(&node.identity, 1, Some(&whole)).search);
    assign(&node, set).await.unwrap();
    let r = node.readiness();
    assert_eq!(r.refusal, None);
    let state = |r: &p::ReportReadinessRequest, placement: &p::SearchPlacement| {
        let id = &placement.artifact.as_ref().unwrap().artifact_id;
        let i = r.artifacts.iter().position(|a| a.artifact_id == *id);
        entry_states(r)[i.unwrap()].clone()
    };
    for placement in &partitions {
        assert_eq!(state(&r, placement), refused_entry("storage-backend"));
    }
    // The other build loads, and the refused one once Control places it again.
    let mut set = snapshot(&node.identity, 2, Some(&split));
    set.search
        .extend(snapshot(&node.identity, 1, Some(&whole)).search);
    assign(&node, set).await.unwrap();
    ready(&node).await;
    stop.cancel();
    scheduler.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_changed_placement_needs_a_revision_after_the_accepted_snapshot_and_at_most_its_own() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let first = build(root.path(), 401, &[("lib.rs", "pub fn first() {}")], 4096);
    let second = build(root.path(), 402, &[("lib.rs", "pub fn second() {}")], 4096);
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    assign(&node, snapshot(&node.identity, 2, Some(&first)))
        .await
        .unwrap();
    assert_eq!(refused(&node), None);
    for revision in [1, 2, 6] {
        let mut set = snapshot(&node.identity, 5, Some(&second));
        for placement in &mut set.search {
            placement.assignment_revision = revision;
        }
        assign(&node, set).await.unwrap();
        assert_eq!(
            refused(&node),
            Some((5, "stale-assignment".into())),
            "{revision}"
        );
        assert_eq!(node.readiness().snapshot_revision, 2);
    }
    // The kept placement keeps its revision 2; the new one was written at 3.
    let mut set = snapshot(&node.identity, 5, Some(&second));
    for placement in &mut set.search {
        placement.assignment_revision = 3;
    }
    set.search
        .extend(snapshot(&node.identity, 2, Some(&first)).search);
    assign(&node, set).await.unwrap();
    assert_eq!(refused(&node), None);
    assert_eq!(node.readiness().snapshot_revision, 5);
}
