#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::ArtifactKind;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

#[derive(Clone, Debug)]
struct Logged {
    name: String,
    level: tracing::Level,
    fields: BTreeMap<String, String>,
}

struct Capture(Arc<Mutex<Vec<Logged>>>);
struct Fields<'a>(&'a mut BTreeMap<String, String>);
impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = BTreeMap::new();
        event.record(&mut Fields(&mut fields));
        self.0.lock().unwrap().push(Logged {
            name: event.metadata().name().into(),
            level: *event.metadata().level(),
            fields,
        });
    }
}

fn captured() -> &'static Arc<Mutex<Vec<Logged>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<Logged>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Arc::new(Mutex::new(vec![]));
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(tracing_subscriber::filter::LevelFilter::INFO)
                .with(Capture(logs.clone())),
        )
        .unwrap();
        logs
    })
}

/// Waits for an event of `node` named `name`; only events visible at `INFO` are captured.
async fn logged(node: &Node, name: &str) -> Logged {
    let incarnation = node.identity.incarnation.to_string();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(e) = captured()
                .lock()
                .unwrap()
                .iter()
                .find(|e| e.name == name && e.fields.get("incarnation") == Some(&incarnation))
            {
                return e.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {name} event"))
}

fn start(
    config: corfedo_runtime::SearchConfig,
    store: Arc<dyn ArtifactStorage>,
) -> (
    Arc<Node>,
    CancellationToken,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    captured();
    let node = Node::open(config, BTreeMap::from([("local".into(), store)])).unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    (node, stop, run)
}

#[tokio::test]
async fn a_load_memory_estimate_failure_is_logged_as_terminal() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut output = build(root.path(), 501, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    for (a, _) in &mut output.artifacts {
        if a.kind() == ArtifactKind::Shard {
            *a = declaring(a, 1);
        }
    }
    upload(local.as_ref(), &output).await;
    let (node, stop, run) = start(node_config(root.path()), local);
    assign(&node, snapshot(&node.identity, 7, Some(&output)))
        .await
        .unwrap();
    let e = logged(&node, "corfedo_load_failed").await;
    assert_eq!(e.level, tracing::Level::ERROR);
    assert_eq!(e.fields["code"], "load-memory-estimate");
    assert_eq!(e.fields["kind"], "shard");
    assert_eq!(e.fields["tenant"], TENANT);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn memory_capacity_rejection_logs_the_required_and_available_memory() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let large = build(
        root.path(),
        502,
        &[("a.txt", &"x".repeat(256 * 1024))],
        512 * 1024,
    );
    upload(local.as_ref(), &large).await;
    let mut config = node_config(root.path());
    config.max_memory_bytes = 16 * 1024 * 1024;
    managing(&mut config, 128 * 1024);
    let (node, stop, run) = start(config, local);
    assign(&node, snapshot(&node.identity, 1, Some(&large)))
        .await
        .unwrap();
    let e = logged(&node, "corfedo_load_memory_capacity").await;
    assert_eq!(e.level, tracing::Level::ERROR);
    assert_eq!(e.fields["code"], "load-memory-capacity");
    assert_eq!(e.fields["declared"], "0");
    assert_eq!(e.fields["available"], (128 * 1024).to_string());
    assert!(e.fields["required"].parse::<u64>().unwrap() > 128 * 1024);
    assert!(e.fields.contains_key("artifact"));
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn storage_failure_logs_retries_then_recovery() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 503, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    let mut config = node_config(root.path());
    config.common.retry_ms = 500;
    let (node, stop, run) = start(config, local.clone());
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let e = logged(&node, "corfedo_load_retry").await;
    assert_eq!(e.level, tracing::Level::WARN);
    assert_eq!(e.fields["code"], "artifact-storage");
    assert_eq!(e.fields["kind"], "shard");
    assert_eq!(e.fields["attempt"], "1");
    assert_eq!(e.fields["retry_ms"], "500");
    upload(local.as_ref(), &output).await;
    let e = logged(&node, "corfedo_load_recovered").await;
    assert_eq!(e.level, tracing::Level::INFO);
    assert_eq!(e.fields["attempt"], "2");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn exhausted_storage_retries_are_logged_as_terminal() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 504, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    let (node, stop, run) = start(node_config(root.path()), local);
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let e = logged(&node, "corfedo_load_failed").await;
    assert_eq!(e.fields["code"], "artifact-storage");
    assert_eq!(e.fields["attempt"], "3");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_invalid_shard_is_logged() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 505, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    upload(local.as_ref(), &output).await;
    // Overwrite the stored objects so their content no longer matches the references.
    for (reference, _) in &output.artifacts {
        let path = root
            .path()
            .join("objects")
            .join(reference.location().key().as_str());
        std::fs::write(path, b"corrupt").unwrap();
    }
    let (node, stop, run) = start(node_config(root.path()), local);
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let shard = output
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == ArtifactKind::Shard)
        .unwrap()
        .0
        .clone();
    let e = logged(&node, "corfedo_load_failed").await;
    assert_eq!(e.fields["code"], "invalid-artifact");
    assert_eq!(e.fields["artifact"], shard.id().to_string());
    assert_eq!(
        e.fields["repository"],
        shard.content().repository_id.get().to_string()
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}
