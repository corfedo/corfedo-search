#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::{Indexer, outbox::Outbox};
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn refused_reporting_keeps_renewing_and_received_retires_without_claiming_acceptance() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    config.common.shutdown_ms = 5_000;
    fake.receipt_mode.store(true, Ordering::SeqCst);
    fake.transient_complete.store(true, Ordering::SeqCst);
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 91));
    let storage = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(indexer.clone().run(stop.clone()));
    let Event::Complete(first) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    assert!(matches!(
        first.outcome,
        Some(p::complete_build_request::Outcome::Manifest(_))
    ));
    event(&mut events, |e| matches!(e, Event::Renew(_))).await;
    event(&mut events, |e| matches!(e, Event::Heartbeat(h) if h.indexer.as_ref().is_some_and(|w| w.occupied_slots == 1 && w.active_builds[0].phase == p::BuildPhase::Reporting as i32))).await;
    let Event::Complete(retry) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    assert_eq!(retry, first);
    fake.transient_complete.store(false, Ordering::SeqCst);
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        Outbox::open(config.common.data_dir.join("outbox"), 16)
            .unwrap()
            .recover()
            .unwrap()
            .is_empty()
    );
    assert_eq!(indexer.finished_builds(), (0, 0));
    assert_eq!(fake.accepted.lock().unwrap().len(), 1);
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn lost_receipt_ack_then_renewal_fence_preserves_exact_report_until_receipt_replay() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    config.common.shutdown_ms = 5_000;
    config.common.retry_ms = 200;
    fake.receipt_mode.store(true, Ordering::SeqCst);
    fake.lost_ack.store(true, Ordering::SeqCst);
    fake.block_completion.store(true, Ordering::SeqCst);
    fake.completion_gate.add_permits(1);
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 92));
    let storage = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let Event::Complete(first) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    // Wait for the fake Control's receipt commit before fencing renewals.
    tokio::time::timeout(Duration::from_secs(5), async {
        while fake.accepted.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fake.renew_decision
        .store(p::LeaseDecision::Fenced as i32, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), async {
        while indexer.activity().occupied_slots != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&first.completion_id)
            .unwrap()
            .to_string()],
        first
    );
    let Event::Complete(replay) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    assert_eq!(replay, first);
    fake.completion_gate.add_permits(1);
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(outbox.recover().unwrap().is_empty());
    assert_eq!(fake.accepted.lock().unwrap().len(), 1);
    // The fenced renewal ended the attempt, but its report was received: no build failed.
    assert_eq!(indexer.finished_builds(), (0, 0));
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn total_output_budget_rejects_before_publishing_any_member() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    config.common.shutdown_ms = 5_000;
    let mut bounded = assignment(url, &exact, 93);
    bounded.max_output_bytes = 1;
    fake.assignments.lock().unwrap().push_back(bounded);
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (storage, _entered) = GateStorage::new(local, None);
    storage.gate.add_permits(20);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let Event::Complete(report) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    assert!(
        matches!(report.outcome, Some(p::complete_build_request::Outcome::Failure(f)) if f.kind == p::BuildFailureKind::ResourceLimit as i32)
    );
    assert_eq!(storage.uploads.load(Ordering::SeqCst), 0);
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn completion_timeouts_leave_reporting_renewal_and_the_slot_live() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.rpc_timeout_ms = 100;
    config.common.shutdown_ms = 5_000;
    config.slots = 1;
    fake.receipt_mode.store(true, Ordering::SeqCst);
    fake.block_completion.store(true, Ordering::SeqCst);
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 94));
    let storage = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let mut task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let Event::Complete(first) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    let second = tokio::select! {
        event = event(&mut events, |e| matches!(e, Event::Complete(_))) => match event {
            Event::Complete(report) => report,
            _ => unreachable!(),
        },
        result = &mut task => panic!("indexer exited before retry: {result:?}"),
    };
    assert_eq!(first, second);
    event(&mut events, |e| matches!(e, Event::Renew(_))).await;
    assert_eq!(indexer.activity().occupied_slots, 1);
    assert_eq!(
        indexer.activity().active_builds[0].phase,
        p::BuildPhase::Reporting as i32
    );
    let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&first.completion_id)
            .unwrap()
            .to_string()],
        first
    );
    fake.block_completion.store(false, Ordering::SeqCst);
    fake.completion_gate.add_permits(8);
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(outbox.recover().unwrap().is_empty());
    assert_eq!(indexer.finished_builds().0, 0);
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn renewal_response_past_known_expiry_cannot_revive_reporting_authority() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.rpc_timeout_ms = 5_000;
    config.common.shutdown_ms = 5_000;
    config.slots = 1;
    fake.receipt_mode.store(true, Ordering::SeqCst);
    fake.renew_delay_ms.store(3_000, Ordering::SeqCst);
    fake.transient_complete.store(true, Ordering::SeqCst);
    let mut assigned = assignment(url, &exact, 95);
    assigned.lease.as_mut().unwrap().expires_at = Some(expiry(2));
    fake.assignments.lock().unwrap().push_back(assigned);
    let storage = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let Event::Complete(first) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    assert!(matches!(
        first.outcome,
        Some(p::complete_build_request::Outcome::Manifest(_))
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        while indexer.activity().occupied_slots != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&first.completion_id)
            .unwrap()
            .to_string()],
        first
    );
    // Let the delayed successful server response pass; no local task may resume its authority.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(indexer.activity().occupied_slots, 0);
    while events.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(100)).await;
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::Renew(_)));
    }
    fake.transient_complete.store(false, Ordering::SeqCst);
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(outbox.recover().unwrap().is_empty());
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn a_renewal_in_flight_when_execution_ends_extends_the_reporting_lease() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.rpc_timeout_ms = 10_000;
    config.common.shutdown_ms = 5_000;
    config.slots = 1;
    fake.block_renewal.store(true, Ordering::SeqCst);
    fake.block_completion.store(true, Ordering::SeqCst);
    let lease = Duration::from_secs(3);
    let started = tokio::time::Instant::now();
    let mut assigned = assignment(url, &exact, 96);
    assigned.lease.as_mut().unwrap().expires_at = Some(expiry(lease.as_secs()));
    fake.assignments.lock().unwrap().push_back(assigned);
    let storage = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    // The first renewal is held while the build executes and reports.
    let first = event(&mut events, |e| {
        matches!(e, Event::Renew(_) | Event::Complete(_))
    })
    .await;
    assert!(
        matches!(first, Event::Renew(_)),
        "renewal before the report"
    );
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    // Execution has ended; the renewal in flight is kept rather than sent again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::Renew(_)), "renewal sent again");
    }
    assert!(
        started.elapsed() < lease,
        "the lease ran out before the renewal was answered"
    );
    fake.block_renewal.store(false, Ordering::SeqCst);
    fake.renewal_gate.add_permits(1);
    // Its acknowledgment carries the report past the assigned lease.
    tokio::time::sleep_until(started + lease + Duration::from_millis(500)).await;
    assert_eq!(indexer.activity().occupied_slots, 1);
    fake.block_completion.store(false, Ordering::SeqCst);
    fake.completion_gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(10), async {
        while indexer.activity().occupied_slots != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(indexer.finished_builds(), (1, 0));
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    server_stop.cancel();
    server.await.unwrap();
}
