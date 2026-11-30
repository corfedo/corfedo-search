#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::MemoryClass;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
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
        if event.metadata().name() == "corfedo_shard_verified"
            && let Some(sender) = self.entered.lock().unwrap().take()
        {
            let _ = sender.send(());
            let _ = self.release.lock().unwrap().recv();
        }
    }
}

#[tokio::test]
async fn aborting_scheduler_cannot_release_a_running_blocking_preparation_charge() {
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Gate {
        entered: Mutex::new(Some(entered)),
        release: Mutex::new(held),
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 410, &[("a.rs", "pub fn alpha() {}")], 4096);
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let run = tokio::spawn(node.clone().run_scheduler(CancellationToken::new()));
    node.reconcile(snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .unwrap()
        .unwrap();
    let charge = node.memory_usage().classes[MemoryClass::Loading as usize];
    assert!(charge > 0);
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert_eq!(node.memory_usage().used, charge);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while node.memory_usage().used != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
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
}
