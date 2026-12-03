#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::{Indexer, outbox::Outbox};
use corfedo_protocol::engine as p;
use support::*;

fn completion() -> p::CompleteBuildRequest {
    p::CompleteBuildRequest {
        authority: Some(p::AttemptAuthority {
            node: Some(p::NodeIdentity {
                node_id: "corfedo-outbox-indexer".into(),
                incarnation: uuid::Uuid::new_v4().as_bytes().to_vec(),
            }),
            build: Some((&content(80, &"a".repeat(40)).build).into()),
        }),
        completion_id: uuid::Uuid::new_v4().as_bytes().to_vec(),
        outcome: Some(p::complete_build_request::Outcome::Failure(
            p::BuildFailure {
                kind: p::BuildFailureKind::Cancelled as i32,
                diagnostics: vec![],
            },
        )),
    }
}

#[tokio::test]
async fn restart_discards_interrupted_staging_and_preserves_committed_reports() {
    let root = tempfile::tempdir().unwrap();
    let mut config = indexer_config(root.path());
    config.slots = 1;
    config.max_pending_results = 2;
    let path = config.common.data_dir.join("outbox");
    let outbox = Outbox::open(path.clone(), 2).unwrap();
    let committed = completion();
    outbox.persist(&committed).unwrap();
    let interrupted = path.join(".corfedo-record-interrupted");
    std::fs::write(&interrupted, b"incomplete record").unwrap();
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        Default::default(),
    )
    .unwrap();
    assert!(!interrupted.exists());
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&committed.completion_id)
            .unwrap()
            .to_string()],
        committed
    );
    let next = completion();
    outbox.persist(&next).unwrap();
    assert_eq!(outbox.recover().unwrap().len(), 2);
    assert!(outbox.persist(&completion()).is_err());
    drop(indexer);
}

#[test]
fn in_progress_staging_is_not_terminal_capacity_and_conflicts_preserve_evidence() {
    let root = tempfile::tempdir().unwrap();
    let outbox = Outbox::open(root.path().to_owned(), 1).unwrap();
    let staging = root.path().join(".corfedo-record-active");
    std::fs::write(&staging, b"owned by a writer").unwrap();
    let committed = completion();
    outbox.persist(&committed).unwrap();
    assert!(staging.exists());
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&committed.completion_id)
            .unwrap()
            .to_string()],
        committed
    );
    let mut conflict = committed.clone();
    conflict.outcome = Some(p::complete_build_request::Outcome::Failure(
        p::BuildFailure {
            kind: p::BuildFailureKind::Storage as i32,
            diagnostics: vec![],
        },
    ));
    assert!(outbox.persist(&conflict).is_err());
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&committed.completion_id)
            .unwrap()
            .to_string()],
        committed
    );
    let record = root.path().join(format!(
        "{}.pending",
        uuid::Uuid::from_slice(&committed.completion_id).unwrap()
    ));
    std::fs::write(&record, b"truncated record").unwrap();
    assert!(outbox.recover().is_err());
    assert!(record.exists());
}

#[test]
fn only_the_first_retirement_of_a_report_removes_it() {
    let root = tempfile::tempdir().unwrap();
    let outbox = Outbox::open(root.path().to_owned(), 1).unwrap();
    let report = completion();
    outbox.persist(&report).unwrap();
    let id = uuid::Uuid::from_slice(&report.completion_id)
        .unwrap()
        .to_string();
    assert!(outbox.retire(&id).unwrap());
    assert!(!outbox.retire(&id).unwrap());
    assert!(outbox.recover().unwrap().is_empty());
}

#[test]
fn recovery_and_accepted_removal_are_consistent_under_concurrent_access() {
    use std::sync::{Arc, Barrier};
    let root = tempfile::tempdir().unwrap();
    let outbox = Arc::new(Outbox::open(root.path().to_owned(), 1).unwrap());
    let results: Vec<_> = (0..64).map(|_| completion()).collect();
    let barrier = Arc::new(Barrier::new(3));
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut observed = Vec::new();
            for _ in &results {
                barrier.wait();
                observed.push(outbox.recover().map(|r| r.len()));
                barrier.wait();
            }
            observed
        });
        let remover = scope.spawn(|| {
            let mut removed = Vec::new();
            for result in &results {
                barrier.wait();
                removed.push(
                    outbox.retire(
                        &uuid::Uuid::from_slice(&result.completion_id)
                            .unwrap()
                            .to_string(),
                    ),
                );
                barrier.wait();
            }
            removed
        });
        let mut persisted = Vec::new();
        for result in &results {
            persisted.push(outbox.persist(result));
            barrier.wait();
            barrier.wait();
        }
        for observed in reader.join().unwrap() {
            assert!(observed.unwrap() <= 1);
        }
        for removed in remover.join().unwrap() {
            removed.unwrap();
        }
        for result in persisted {
            result.unwrap();
        }
        assert!(outbox.recover().unwrap().is_empty());
    });
}

#[tokio::test]
async fn simultaneous_replays_are_single_flight_and_remove_one_durable_result() {
    use std::sync::atomic::Ordering;
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.block_completion.store(true, Ordering::SeqCst);
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        Default::default(),
    )
    .unwrap();
    let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
    let committed = completion();
    let authority = committed.authority.as_ref().unwrap();
    let build = authority.build.as_ref().unwrap();
    fake.issued
        .lock()
        .unwrap()
        .insert(build.build_id.to_vec(), build.attempt);
    outbox.persist(&committed).unwrap();
    let first = tokio::spawn({
        let indexer = indexer.clone();
        async move { indexer.replay().await }
    });
    let second = tokio::spawn({
        let indexer = indexer.clone();
        async move { indexer.replay().await }
    });
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        events.try_recv().is_err(),
        "duplicate replay bypassed single flight"
    );
    fake.completion_gate.add_permits(1);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(fake.accepted.lock().unwrap().len(), 1);
    assert!(outbox.recover().unwrap().is_empty());
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_blocked_reporting_and_preserves_pending_outcomes() {
    use std::{sync::atomic::Ordering, time::Duration};
    use tokio_util::sync::CancellationToken;
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.block_completion.store(true, Ordering::SeqCst);
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.shutdown_ms = 100;
    config.common.rpc_timeout_ms = 60_000;
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        Default::default(),
    )
    .unwrap();
    let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
    let committed = completion();
    outbox.persist(&committed).unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(indexer.run(stop.clone()));
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // An indexer does not announce its stop.
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::Stop(_)), "{event:?}");
    }
    assert_eq!(
        outbox.recover().unwrap()[&uuid::Uuid::from_slice(&committed.completion_id)
            .unwrap()
            .to_string()],
        committed
    );
    assert!(fake.accepted.lock().unwrap().is_empty());
    fake.block_completion.store(false, Ordering::SeqCst);
    fake.completion_gate.add_permits(4);
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn receipt_and_terminal_decisions_retire_while_unknown_or_conflicting_ones_keep_reports() {
    for decision in [4, 5, 6, 7, 3, 0, 123] {
        let root = tempfile::tempdir().unwrap();
        let (fake, endpoint, _events, server_stop, server) = FakePlatform::spawn().await;
        *fake.completion_override.lock().unwrap() = Some(p::CompleteBuildResponse { decision });
        let mut config = indexer_config(root.path());
        config.common.platform_endpoint = endpoint;
        let indexer = Indexer::open(
            config.clone(),
            support::platform(
                &config.common,
                corfedo_runtime::identity::EngineRole::Indexer,
            ),
            Default::default(),
        )
        .unwrap();
        let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
        let report = completion();
        outbox.persist(&report).unwrap();
        assert_eq!(indexer.replay().await.is_ok(), (4..=7).contains(&decision));
        if (4..=7).contains(&decision) {
            assert!(outbox.recover().unwrap().is_empty());
        } else {
            assert_eq!(
                outbox.recover().unwrap()[&uuid::Uuid::from_slice(&report.completion_id)
                    .unwrap()
                    .to_string()],
                report
            );
            assert_eq!(indexer.phase(), corfedo_runtime::ProcessState::Draining);
        }
        server_stop.cancel();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn a_blocked_report_leaves_one_delivery_slot_for_other_due_reports() {
    use std::sync::atomic::Ordering;
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    fake.block_completion.store(true, Ordering::SeqCst);
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        Default::default(),
    )
    .unwrap();
    let outbox = Outbox::open(config.common.data_dir.join("outbox"), 16).unwrap();
    for _ in 0..3 {
        outbox.persist(&completion()).unwrap();
    }
    let run = tokio::spawn(async move { indexer.replay().await });
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(events.try_recv().is_err());
    fake.completion_gate.add_permits(1);
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    fake.completion_gate.add_permits(2);
    run.await.unwrap().unwrap();
    assert!(outbox.recover().unwrap().is_empty());
    server_stop.cancel();
    server.await.unwrap();
}
