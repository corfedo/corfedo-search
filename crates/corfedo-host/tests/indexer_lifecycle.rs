#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::Indexer;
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
async fn enforced_capacity_truthful_progress_renewal_and_drain() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.shutdown_ms = 10000;
    for id in 1..=3 {
        fake.assignments
            .lock()
            .unwrap()
            .push_back(assignment(url.clone(), &exact, id));
    }
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(indexer.clone().run(stop));
    entered.recv().await.unwrap();
    entered.recv().await.unwrap();
    let hb = event(&mut events, |e| {
        matches!(
            e,
            Event::Heartbeat(h) if h.indexer.as_ref().is_some_and(|w| w.occupied_slots == 2)
        )
    })
    .await;
    assert!(matches!(hb,Event::Heartbeat(h) if h.indexer.as_ref().unwrap().active_builds.len()==2));
    assert_eq!(fake.assignments.lock().unwrap().len(), 1);
    indexer.drain();
    event(&mut events, |e| matches!(e, Event::Renew(_))).await;
    let progress = event(&mut events, |e| {
        matches!(
            e,
            Event::Progress(p) if p.progress.as_ref().is_some_and(|v| {
                v.files_processed > 0 && v.bytes_processed > 0 && v.symbols_extracted > 0
            })
        )
    })
    .await;
    assert!(matches!(progress,Event::Progress(p) if p.sequence>0));
    store.gate.add_permits(16);
    task.await.unwrap().unwrap();
    assert_eq!(indexer.activity().occupied_slots, 0);
    assert_eq!(indexer.finished_builds().0, 2);
    assert_eq!(fake.assignments.lock().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_dir(config.common.data_dir.join("work"))
            .unwrap()
            .count(),
        0
    );
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn renewal_refusal_fences_manifest_and_success() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.shutdown_ms = 10_000;
    config.slots = 1;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 4));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(indexer.clone().run(stop.clone()));
    entered.recv().await.unwrap();
    fake.renew_decision
        .store(p::LeaseDecision::Revoked as i32, Ordering::SeqCst);
    let cancellation = store.cancellations.lock().unwrap()[0].clone();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !cancellation.is_cancelled() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("renewal cancellation watchdog");
    indexer.drain();
    store.gate.add_permits(16);
    task.await.unwrap().unwrap();
    let completed = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    assert!(
        matches!(completed,Event::Complete(c) if matches!(c.outcome,Some(p::complete_build_request::Outcome::Failure(_))))
    );
    assert!(store.uploads.load(Ordering::SeqCst) < 4);
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn every_required_publication_failure_is_terminal_failure() {
    for kind in [
        ArtifactKind::Shard,
        ArtifactKind::Dependencies,
        ArtifactKind::BuildManifest,
    ] {
        let root = tempfile::tempdir().unwrap();
        let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
        let (url, exact, _) = git_fixture(root.path());
        let mut config = indexer_config(root.path());
        config.common.platform_endpoint = endpoint;
        config.slots = 1;
        fake.assignments
            .lock()
            .unwrap()
            .push_back(assignment(url, &exact, 5));
        let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
        let (store, _entered) = GateStorage::new(local, Some(kind));
        store.gate.add_permits(16);
        let indexer = Indexer::open(
            config.clone(),
            support::platform(
                &config.common,
                corfedo_runtime::identity::EngineRole::Indexer,
            ),
            BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
        )
        .unwrap();
        let stop = CancellationToken::new();
        let task = tokio::spawn(indexer.clone().run(stop));
        let completed = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
        assert!(
            matches!(completed,Event::Complete(c) if matches!(c.outcome,Some(p::complete_build_request::Outcome::Failure(ref f)) if f.kind==p::BuildFailureKind::Storage as i32))
        );
        indexer.drain();
        task.await.unwrap().unwrap();
        assert_eq!(indexer.finished_builds().1, 1);
        server_stop.cancel();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn lost_ack_and_durable_restart_replay_do_not_upload_twice() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 6));
    fake.transient_complete.store(true, Ordering::SeqCst);
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, _entered) = GateStorage::new(local, None);
    store.gate.add_permits(16);
    let stores = BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        stores.clone(),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let completion = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    let Event::Complete(first) = completion else {
        unreachable!()
    };
    indexer.drain();
    task.await.unwrap().unwrap();
    let incarnation = indexer.identity.clone();
    drop(indexer);
    assert_eq!(store.uploads.load(Ordering::SeqCst), 4);
    fake.transient_complete.store(false, Ordering::SeqCst);
    fake.lost_ack.store(true, Ordering::SeqCst);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        stores,
    )
    .unwrap();
    assert_ne!(incarnation, indexer.identity);
    indexer.replay().await.unwrap();
    assert_eq!(
        fake.accepted.lock().unwrap().get(&first.completion_id),
        Some(&first)
    );
    tokio::time::sleep(std::time::Duration::from_millis(
        u64::from(config.common.retry_ms) * 2,
    ))
    .await;
    indexer.replay().await.unwrap();
    indexer.replay().await.unwrap();
    assert_eq!(store.uploads.load(Ordering::SeqCst), 4);
    assert_eq!(
        std::fs::read_dir(config.common.data_dir.join("outbox"))
            .unwrap()
            .count(),
        0
    );
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn reregister_keeps_one_incarnation_and_active_attempts() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 7));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    entered.recv().await.unwrap();
    event(&mut events, |e| matches!(e, Event::Register(_))).await;
    fake.lifecycle_decision
        .store(p::LifecycleDecision::Reregister as i32, Ordering::SeqCst);
    let registration = event(&mut events, |e| matches!(e, Event::Register(_))).await;
    assert!(matches!(registration,Event::Register(r) if r.node==Some((&indexer.identity).into())));
    assert_eq!(indexer.activity().occupied_slots, 1);
    indexer.drain();
    store.gate.add_permits(8);
    task.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn indexer_reregisters_after_control_connection_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 8));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    entered.recv().await.unwrap();
    event(&mut events, |e| matches!(e, Event::Register(_))).await;
    // A TLS connection that Control drops surfaces as an h2 error without a gRPC status.
    *fake.control_failure.lock().unwrap() = Some(tonic::Status::unknown(
        "h2 protocol error: peer closed connection without sending TLS close_notify",
    ));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !task.is_finished(),
        "the indexer exited when Control went away"
    );
    assert_eq!(indexer.activity().occupied_slots, 1);
    *fake.control_failure.lock().unwrap() = None;
    let registration = event(&mut events, |e| matches!(e, Event::Register(_))).await;
    assert!(matches!(registration,Event::Register(r) if r.node==Some((&indexer.identity).into())));
    indexer.drain();
    store.gate.add_permits(8);
    task.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn invalid_credentials_lease_and_policy_fail_before_git() {
    for case in 0..17 {
        let root = tempfile::tempdir().unwrap();
        let (fake, endpoint, _events, server_stop, server) = FakePlatform::spawn().await;
        let mut config = indexer_config(root.path());
        config.common.platform_endpoint = endpoint;
        let mut a = assignment("file:///does/not/exist".into(), &"a".repeat(40), 8);
        let basic = |username: &str, password: &str, expires_at| {
            Some(p::CloneCredential {
                method: Some(p::clone_credential::Method::HttpBasic(
                    p::HttpBasicCredential {
                        username: username.into(),
                        password: password.into(),
                    },
                )),
                expires_at,
            })
        };
        let https = |a: &mut p::BuildAssignment, credential| {
            let c = a.clone_configuration.as_mut().unwrap();
            c.url = "https://example.invalid/corfedo.git".into();
            c.credential = credential;
        };
        match case {
            0 => https(
                &mut a,
                Some(p::CloneCredential {
                    method: None,
                    expires_at: None,
                }),
            ),
            1 => {
                a.lease.as_mut().unwrap().expires_at = Some(prost_types::Timestamp {
                    seconds: 1,
                    nanos: 0,
                })
            }
            2 => a.policy.as_mut().unwrap().max_partition_bytes = 0,
            // Credentials are served over https only.
            3 => a.clone_configuration.as_mut().unwrap().credential = basic("user", "secret", None),
            5 => a.max_output_bytes = 0,
            6 => a.policy.as_mut().unwrap().max_dependency_file_bytes = 0,
            7 => {
                a.policy.as_mut().unwrap().max_dependency_file_bytes =
                    corfedo_indexer::MAX_DEPENDENCY_FILE_BYTES as u64 + 1
            }
            8 => https(&mut a, basic("", "secret", None)),
            9 => https(&mut a, basic("user\nhost=evil", "secret", None)),
            10 => https(&mut a, basic("user", &"s".repeat(4097), None)),
            11 => https(&mut a, basic(&"u".repeat(257), "secret", None)),
            12 => {
                a.clone_configuration.as_mut().unwrap().url =
                    "https://user@example.invalid/corfedo.git".into()
            }
            13 => a.policy.as_mut().unwrap().dense_encoded_percent = 101,
            16 => a.policy.as_mut().unwrap().dense_long_line_percent = 101,
            14 => {
                a.policy.as_mut().unwrap().dense_min_file_bytes =
                    corfedo_indexer::MAX_BUILD_FILE_BYTES as u64 + 1
            }
            15 => {
                a.policy.as_mut().unwrap().dense_long_line_bytes =
                    corfedo_indexer::MAX_BUILD_FILE_BYTES as u64 + 1
            }
            _ => https(
                &mut a,
                basic(
                    "user",
                    "dummy-expired-secret",
                    Some(prost_types::Timestamp {
                        seconds: 1,
                        nanos: 0,
                    }),
                ),
            ),
        };
        fake.assignments.lock().unwrap().push_back(a);
        let stores = corfedo_runtime::storage::factory(&config.common.storage)
            .await
            .unwrap();
        let indexer = Indexer::open(
            config.clone(),
            support::platform(
                &config.common,
                corfedo_runtime::identity::EngineRole::Indexer,
            ),
            stores,
        )
        .unwrap();
        assert!(indexer.run(CancellationToken::new()).await.is_err());
        assert_eq!(
            std::fs::read_dir(config.common.data_dir.join("work"))
                .unwrap()
                .count(),
            0
        );
        server_stop.cancel();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn forced_shutdown_cancels_and_joins_publication_before_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 60));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(indexer.clone().run(stop.clone()));
    entered.recv().await.unwrap();
    stop.cancel();
    // A phase observation is the synchronization point for forced shutdown, not an elapsed-time assertion.
    while indexer.phase() != corfedo_runtime::ProcessState::Shutdown {
        tokio::task::yield_now().await;
    }
    assert!(!run.is_finished());
    assert_eq!(
        std::fs::read_dir(config.common.data_dir.join("work"))
            .unwrap()
            .count(),
        1
    );
    store.gate.add_permits(1);
    run.await.unwrap().unwrap();
    let pending =
        corfedo_host::indexer::outbox::Outbox::open(config.common.data_dir.join("outbox"), 16)
            .unwrap()
            .recover()
            .unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending.values().all(|c| matches!(
        c.outcome,
        Some(p::complete_build_request::Outcome::Failure(_))
    )));
    drop(indexer);
    let recovered = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        Default::default(),
    )
    .unwrap();
    recovered.replay().await.unwrap();
    let result = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    assert!(
        matches!(result,Event::Complete(c) if matches!(c.outcome,Some(p::complete_build_request::Outcome::Failure(_))))
    );
    assert_eq!(
        std::fs::read_dir(config.common.data_dir.join("work"))
            .unwrap()
            .count(),
        0
    );
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn authoritative_expired_renewal_cancels_the_attempt() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 61));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let run = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    // Renewals grant valid leases until the attempt is held in publication; the next
    // renewal returns an expired lease and must cancel the attempt.
    entered.recv().await.unwrap();
    *fake.renew_expiry.lock().unwrap() = Some(prost_types::Timestamp {
        seconds: 1,
        nanos: 0,
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            {
                let cancellations = store.cancellations.lock().unwrap();
                if !cancellations.is_empty() && cancellations.iter().all(|c| c.is_cancelled()) {
                    break;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("expired renewal cancels the publication");
    store.gate.add_permits(64);
    let result = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    assert!(
        matches!(result,Event::Complete(c) if matches!(c.outcome,Some(p::complete_build_request::Outcome::Failure(_))))
    );
    indexer.drain();
    run.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn empty_successful_and_disabled_datasets_are_explicit_in_manifest() {
    for enabled in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
        let (url, _, _) = git_fixture(root.path());
        let path = root.path().join("git");
        std::fs::remove_file(path.join("lib.rs")).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["commit", "-qam", "empty fixture"])
                .current_dir(&path)
                .status()
                .unwrap()
                .success()
        );
        let revision = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(path)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let mut config = indexer_config(root.path());
        config.common.platform_endpoint = endpoint;
        let mut a = assignment(url, revision.trim(), 62);
        a.policy.as_mut().unwrap().dependencies_enabled = enabled;
        fake.assignments.lock().unwrap().push_back(a);
        let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
        let indexer = Indexer::open(
            config.clone(),
            support::platform(
                &config.common,
                corfedo_runtime::identity::EngineRole::Indexer,
            ),
            BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]),
        )
        .unwrap();
        let run = tokio::spawn(indexer.clone().run(CancellationToken::new()));
        let result = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
        let Event::Complete(c) = result else {
            unreachable!()
        };
        let Some(p::complete_build_request::Outcome::Manifest(r)) = c.outcome else {
            panic!("empty success")
        };
        let r: ArtifactReference = (&r).try_into().unwrap();
        let dest = root.path().join("manifest");
        local.download(&r, &dest).await.unwrap();
        let manifest: BuildManifest =
            corfedo_shard::decode_dataset(&std::fs::read(dest).unwrap(), &r).unwrap();
        assert_eq!(
            manifest.dependencies(),
            if enabled {
                DatasetStatus::Empty
            } else {
                DatasetStatus::Disabled
            }
        );
        indexer.drain();
        run.await.unwrap().unwrap();
        server_stop.cancel();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn lease_renewal_continues_while_progress_rpc_is_blocked() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 70));
    fake.block_progress.store(true, Ordering::SeqCst);
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, mut entered) = GateStorage::new(local, None);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let run = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    event(&mut events, |e| matches!(e, Event::Progress(_))).await;
    entered.recv().await.unwrap();
    indexer.drain();
    for _ in 0..2 {
        event(&mut events, |e| matches!(e, Event::Renew(_))).await;
    }
    assert_eq!(indexer.activity().occupied_slots, 1);
    fake.block_progress.store(false, Ordering::SeqCst);
    fake.progress_gate.add_permits(2);
    store.gate.add_permits(8);
    run.await.unwrap().unwrap();
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn last_progress_report_counts_every_uploaded_byte_before_completion() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    // Uploads end long before the next progress tick, so only the report after execution can carry them.
    config.common.heartbeat_ms = 60_000;
    config.slots = 1;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 80));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let run = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let mut last = None;
    let completion = loop {
        match event(&mut events, |e| {
            matches!(e, Event::Progress(_) | Event::Complete(_))
        })
        .await
        {
            Event::Progress(report) => last = report.progress,
            Event::Complete(completion) => break completion,
            _ => unreachable!(),
        }
    };
    indexer.drain();
    run.await.unwrap().unwrap();
    let Some(p::complete_build_request::Outcome::Manifest(manifest)) = completion.outcome else {
        panic!("manifest")
    };
    assert!(
        last.is_some_and(|v| v.phase == p::BuildPhase::Uploading as i32
            && v.files_processed > 0
            && v.bytes_uploaded > manifest.size_bytes)
    );
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn stale_pending_attempt_is_fenced_without_upload_or_activation() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        corfedo_runtime::storage::factory(&config.common.storage)
            .await
            .unwrap(),
    )
    .unwrap();
    let build = content(71, &"a".repeat(40)).build;
    fake.issued
        .lock()
        .unwrap()
        .insert(build.build_id.as_uuid().as_bytes().to_vec(), 2);
    let completion = p::CompleteBuildRequest {
        authority: Some(p::AttemptAuthority {
            node: Some((&indexer.identity).into()),
            build: Some((&build).into()),
        }),
        completion_id: uuid::Uuid::new_v4().as_bytes().to_vec(),
        outcome: Some(p::complete_build_request::Outcome::Failure(
            p::BuildFailure {
                kind: p::BuildFailureKind::Cancelled as i32,
                diagnostics: vec![],
            },
        )),
    };
    let outbox =
        corfedo_host::indexer::outbox::Outbox::open(config.common.data_dir.join("outbox"), 16)
            .unwrap();
    outbox.persist(&completion).unwrap();
    indexer.replay().await.unwrap();
    event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    assert!(fake.accepted.lock().unwrap().is_empty());
    assert!(outbox.recover().unwrap().is_empty());
    server_stop.cancel();
    server.await.unwrap();
}

/// The runtime directory of a previous process that ended ready, without publishing its end.
fn left_ready(data_dir: &std::path::Path) -> corfedo_runtime::readiness::Report {
    std::fs::create_dir_all(data_dir).unwrap();
    let previous = corfedo_runtime::readiness::Readiness::open(data_dir);
    previous.set_registered(true);
    drop(previous);
    let report = corfedo_runtime::readiness::read(data_dir).unwrap();
    assert!(report.passes(false));
    report
}

#[tokio::test]
async fn an_indexer_that_fails_while_it_starts_has_published_that_it_is_not_ready() {
    let root = tempfile::tempdir().unwrap();
    let config = indexer_config(root.path());
    let data_dir = config.common.data_dir.clone();
    left_ready(&data_dir);

    // The work directory cannot be created, so the start fails before the outbox and the cache.
    std::fs::write(data_dir.join("work"), b"").unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let opened = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    );
    assert!(opened.is_err());
    assert_eq!(
        corfedo_runtime::readiness::read(&data_dir).unwrap(),
        Default::default()
    );
}

#[tokio::test]
async fn an_indexer_that_cannot_read_its_workload_certificate_has_published_that_it_is_not_ready() {
    let root = tempfile::tempdir().unwrap();
    let mut config = indexer_config(root.path());
    let data_dir = config.common.data_dir.clone();
    left_ready(&data_dir);

    // The first step after the runtime directory is taken fails.
    config.common.identity.certificate = root.path().join("absent.pem");
    let error = corfedo_host::indexer::process::run(config, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("absent.pem"), "{error:#}");
    assert_eq!(
        corfedo_runtime::readiness::read(&data_dir).unwrap(),
        Default::default()
    );
}

#[tokio::test]
async fn a_second_indexer_in_a_runtime_directory_fails_on_its_lock_and_publishes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let config = indexer_config(root.path());
    let data_dir = config.common.data_dir.clone();
    let running = left_ready(&data_dir);
    // A running process holds the directory.
    let held = corfedo_runtime::durable::DirectoryLock::acquire(&data_dir).unwrap();

    let error = corfedo_host::indexer::process::run(config, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref(),
            Some(std::fs::TryLockError::WouldBlock)
        ),
        "{error:#}"
    );
    assert_eq!(
        corfedo_runtime::readiness::read(&data_dir).unwrap(),
        running
    );
    drop(held);
}
