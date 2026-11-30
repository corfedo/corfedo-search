#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use support::*;
use tokio_util::sync::CancellationToken;
#[tokio::test]
async fn bounded_compaction_preserves_snapshots_and_skips_small_indexes() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let names: Vec<_> = (0..12).map(|i| format!("file{i}.rs")).collect();
    let files: Vec<_> = names
        .iter()
        .map(|n| (n.as_str(), "pub fn alpha() {}"))
        .collect();
    let output = build(root.path(), 33, &files, 300);
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    let held = node.search().registry().snapshot(TENANT.parse().unwrap());
    let mut changes = node.subscribe();
    while node
        .search()
        .registry()
        .snapshot(TENANT.parse().unwrap())
        .superindex()
        .segment_count()
        > 8
    {
        tokio::time::timeout(Duration::from_secs(30), changes.changed())
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(held.numeric_totals().0, 12);
    assert_eq!(
        node.search()
            .registry()
            .snapshot(TENANT.parse().unwrap())
            .numeric_totals()
            .0,
        12
    );
    node.reconcile(snapshot(&node.identity, 2, None))
        .await
        .unwrap();
    stop.cancel();
    task.await.unwrap().unwrap();
    assert_eq!(held.numeric_totals().0, 12);
    assert!(node.memory_usage().used > 0);
    drop(held);
    assert_eq!(node.memory_usage().used, 0);
}
