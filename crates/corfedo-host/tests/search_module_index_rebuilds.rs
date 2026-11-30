//! Module index rebuilds held at the end of their build: the first index after a start gates
//! readiness, also after a restart from the cache, and a partition 0 installed or withdrawn
//! during a rebuild is followed by another.
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

/// Holds the next armed rebuilds once their index is prepared, until each is released.
struct RebuildGate {
    armed: Mutex<usize>,
    entered: tokio::sync::mpsc::UnboundedSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

struct GateLayer(&'static RebuildGate);
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for GateLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().name() != "corfedo_module_index_prepared" {
            return;
        }
        let gate = self.0;
        {
            let mut armed = gate.armed.lock().unwrap();
            if *armed == 0 {
                return;
            }
            *armed -= 1;
        }
        let _ = gate.entered.send(());
        let _ = gate.release.lock().unwrap().recv();
    }
}

struct Gate {
    entered: tokio::sync::mpsc::UnboundedReceiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

impl Gate {
    /// Holds the next `count` rebuilds of this process.
    fn arm(count: usize) {
        *layer().armed.lock().unwrap() += count;
    }

    async fn entered(&mut self) {
        tokio::time::timeout(Duration::from_secs(30), self.entered.recv())
            .await
            .expect("rebuild watchdog")
            .unwrap();
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }
}
static LAYER: OnceLock<&'static RebuildGate> = OnceLock::new();
fn layer() -> &'static RebuildGate {
    LAYER.get().expect("rebuild gate")
}

/// The process's rebuild gate; tests that use it hold it, one at a time.
async fn gate() -> tokio::sync::MutexGuard<'static, Gate> {
    static GATE: OnceLock<tokio::sync::Mutex<Gate>> = OnceLock::new();
    GATE.get_or_init(|| {
        let (entered_tx, entered) = tokio::sync::mpsc::unbounded_channel();
        let (release, held) = std::sync::mpsc::channel();
        let layer: &'static RebuildGate = Box::leak(Box::new(RebuildGate {
            armed: Mutex::new(0),
            entered: entered_tx,
            release: Mutex::new(held),
        }));
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(GateLayer(layer)),
        )
        .unwrap();
        let _ = LAYER.set(layer);
        tokio::sync::Mutex::new(Gate { entered, release })
    })
    .lock()
    .await
}

fn open(root: &std::path::Path, local: &Arc<LocalFs>) -> Arc<Node> {
    Node::open(
        node_config(root),
        BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap()
}

async fn shard(root: &std::path::Path, local: &LocalFs, repository: u64) -> ArtifactReference {
    let records = module_records(
        repository,
        &format!("acme/repository-{repository}"),
        &["src"],
    );
    records_shard(root, local, repository, repository.into(), &records, None).await
}

fn pin_of(a: &ArtifactReference) -> BuildPin {
    BuildPin::from(a.content())
}

fn states(node: &Node) -> Vec<p::PlacementState> {
    node.readiness()
        .artifacts
        .iter()
        .map(|a| a.state())
        .collect()
}

/// Whether the builds of every shard are loaded.
fn loaded(node: &Node, shards: &[&ArtifactReference]) -> bool {
    let snapshot = node.search().registry().snapshot(TENANT.parse().unwrap());
    shards
        .iter()
        .all(|a| snapshot.active_build(&pin_of(a)).is_some())
}

#[tokio::test]
async fn the_first_module_index_after_a_start_gates_readiness_also_from_the_cache() {
    let mut gate = gate().await;
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let a = shard(root.path(), &local, 42).await;
    let b = shard(root.path(), &local, 43).await;
    let c = shard(root.path(), &local, 44).await;
    for restart in [false, true] {
        if restart {
            // After the restart the shards load from the node's cache only.
            for shard in [&a, &b] {
                local.delete(shard.location().key()).await.unwrap();
            }
        }
        let node = open(root.path(), &local);
        let stop = CancellationToken::new();
        let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
        Gate::arm(1);
        // The restart gets the set the node accepted last.
        let revision = if restart { 3 } else { 1 };
        assign(&node, placed(&node.identity, revision, &[(&a, 1), (&b, 1)]))
            .await
            .unwrap();
        gate.entered().await;
        // The shards are loaded and no index is in service.
        until(&node, || loaded(&node, &[&a, &b])).await;
        assert_eq!(states(&node), vec![p::PlacementState::Loading; 2]);
        assert!(node.module_index(TENANT.parse().unwrap()).is_none());
        gate.release();
        ready(&node).await;
        indexed(&node, &[pin_of(&a), pin_of(&b)]).await;
        if !restart {
            // A later placement is ready when loaded, while the rebuild its install starts is held.
            Gate::arm(1);
            assign(
                &node,
                placed(&node.identity, 2, &[(&a, 1), (&b, 1), (&c, 2)]),
            )
            .await
            .unwrap();
            gate.entered().await;
            until(&node, || {
                states(&node).iter().all(|s| *s == p::PlacementState::Ready)
            })
            .await;
            assert_eq!(
                node.module_index(TENANT.parse().unwrap())
                    .unwrap()
                    .snapshot()
                    .builds(),
                [pin_of(&a), pin_of(&b)]
            );
            gate.release();
            indexed(&node, &[pin_of(&a), pin_of(&b), pin_of(&c)]).await;
            assign(&node, placed(&node.identity, 3, &[(&a, 1), (&b, 1)]))
                .await
                .unwrap();
            indexed(&node, &[pin_of(&a), pin_of(&b)]).await;
        }
        stop.cancel();
        run.await.unwrap().unwrap();
        drop(node);
    }
}

#[tokio::test]
async fn an_install_or_withdrawal_during_a_rebuild_is_followed_by_another() {
    let mut gate = gate().await;
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let a = shard(root.path(), &local, 42).await;
    let b = shard(root.path(), &local, 43).await;
    let c = shard(root.path(), &local, 44).await;
    let node = open(root.path(), &local);
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, placed(&node.identity, 1, &[(&a, 1)]))
        .await
        .unwrap();
    indexed(&node, &[pin_of(&a)]).await;
    // The install of b starts a rebuild of a and b, which is held.
    Gate::arm(2);
    assign(&node, placed(&node.identity, 2, &[(&a, 1), (&b, 2)]))
        .await
        .unwrap();
    gate.entered().await;
    // Meanwhile a is withdrawn and c installed.
    assign(&node, placed(&node.identity, 3, &[(&b, 2), (&c, 3)]))
        .await
        .unwrap();
    until(&node, || loaded(&node, &[&b, &c])).await;
    gate.release();
    // The held rebuild's index goes into service and another rebuild follows.
    indexed(&node, &[pin_of(&a), pin_of(&b)]).await;
    gate.entered().await;
    assert_eq!(
        node.module_index(TENANT.parse().unwrap())
            .unwrap()
            .snapshot()
            .builds(),
        [pin_of(&a), pin_of(&b)]
    );
    gate.release();
    indexed(&node, &[pin_of(&b), pin_of(&c)]).await;
    stop.cancel();
    run.await.unwrap().unwrap();
}
