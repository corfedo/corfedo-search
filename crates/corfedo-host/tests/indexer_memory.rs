#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::Indexer;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

struct Gate {
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Gate {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().name() == "corfedo_build_memory_admitted"
            && let Some(sender) = self.entered.lock().unwrap().take()
        {
            let _ = sender.send(());
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30))
                .unwrap();
        }
    }
}

#[tokio::test]
async fn queued_builds_renew_leases_and_revocation_keeps_running_work_charged() {
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Gate {
        entered: Mutex::new(Some(entered)),
        release: Mutex::new(held),
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, _, _) = git_fixture(root.path());
    let source = url::Url::parse(&url).unwrap().to_file_path().unwrap();
    // About 241 MB estimated per build of the 256 MiB budget, encoding the larger part: 16 bytes per input byte of
    // 6.4 MB of metadata and 88 per token entry of the 1 Mi a partition of 8 MiB may hold. One build runs, the
    // other waits.
    std::fs::write(source.join("large.rs"), "// filler\n".repeat(10000)).unwrap();
    for args in [vec!["add", "."], vec!["commit", "-qm", "memory fixture"]] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&source)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let exact = String::from_utf8(
        std::process::Command::new("git")
            .current_dir(&source)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.shutdown_ms = 10000;
    for id in [31, 32] {
        fake.assignments
            .lock()
            .unwrap()
            .push_back(assignment(url.clone(), exact.trim(), id));
    }
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, _) = GateStorage::new(local, None);
    store.gate.add_permits(16);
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
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while indexer.memory_usage().waiting != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let charged = indexer.memory_usage().used;
    assert!(charged > config.max_build_memory_bytes / 2);
    while events.try_recv().is_ok() {}
    let mut renewed = BTreeSet::new();
    while renewed.len() < 2 {
        if let Event::Renew(authority) = event(&mut events, |e| matches!(e, Event::Renew(_))).await
        {
            renewed.insert(authority.build.unwrap().build_id);
        }
    }
    fake.renew_decision
        .store(p::LeaseDecision::Revoked as i32, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), async {
        while indexer.memory_usage().waiting != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(indexer.memory_usage().used, charged);
    indexer.drain();
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(indexer.memory_usage().used, 0);
    assert!(indexer.memory_usage().peak <= config.max_build_memory_bytes);
    assert_eq!(store.uploads.load(Ordering::SeqCst), 0);
    assert_eq!(indexer.finished_builds().0, 0);
    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn over_capacity_build_reports_sanitized_resource_failure_without_upload() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let (url, _, _) = git_fixture(root.path());
    let source = url::Url::parse(&url).unwrap().to_file_path().unwrap();
    std::fs::write(source.join("large.rs"), "// filler\n".repeat(40000)).unwrap();
    for args in [vec!["add", "."], vec!["commit", "-qm", "capacity fixture"]] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&source)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let exact = String::from_utf8(
        std::process::Command::new("git")
            .current_dir(&source)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, exact.trim(), 33));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let (store, _) = GateStorage::new(local, None);
    store.gate.add_permits(16);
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
    let Event::Complete(completion) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    let Some(p::complete_build_request::Outcome::Failure(failure)) = completion.outcome else {
        panic!("capacity must fail")
    };
    assert_eq!(failure.kind, p::BuildFailureKind::ResourceLimit as i32);
    assert_eq!(failure.diagnostics.len(), 1);
    assert_eq!(failure.diagnostics[0].code, "build-resource-budget");
    assert_eq!(
        failure.diagnostics[0].message,
        "build exceeds memory or output admission"
    );
    indexer.drain();
    task.await.unwrap().unwrap();
    assert_eq!(indexer.memory_usage().used, 0);
    assert_eq!(store.uploads.load(Ordering::SeqCst), 0);
    server_stop.cancel();
    server.await.unwrap();
}
