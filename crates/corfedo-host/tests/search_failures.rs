#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::{ArtifactKind, ArtifactReference};
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use support::*;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn recovered_integrity_only_artifact_cannot_become_ready() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 204, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    let (original, path) = output
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == ArtifactKind::Shard)
        .unwrap();
    let mut bytes = std::fs::read(path).unwrap();
    let (_, ranges) = corfedo_shard::decode_sections(&bytes).unwrap();
    bytes[ranges[2].start] = 0xff;
    let reference = ArtifactReference::new(
        original.id(),
        original.content().clone(),
        original.kind(),
        original.format(),
        original.partition(),
        Sha256::digest(&bytes).into(),
        bytes.len() as u64,
        original.location().clone(),
        original.resident_bytes(),
    )
    .unwrap();
    let cache =
        corfedo_host::search::cache::Cache::open(config.common.data_dir.join("cache")).unwrap();
    let record = corfedo_host::search::cache::CacheRecord {
        reference: reference.clone(),
        file: "source.corfedo".into(),
    };
    std::fs::write(cache.path(&record), bytes).unwrap();
    std::fs::write(
        cache.root().join("source.corfedo.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    assert_eq!(node.activity().2, reference.size_bytes());
    let mut desired = snapshot(&node.identity, 1, Some(&output));
    desired.search[0].artifact = Some((&reference).into());
    assign(&node, desired).await.unwrap();
    let stop = CancellationToken::new();
    let mut changed = node.subscribe();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    loop {
        let report = node.readiness();
        assert!(
            report
                .artifacts
                .iter()
                .all(|a| a.state != p::PlacementState::Ready as i32)
        );
        if let Some(failure) = report
            .artifacts
            .iter()
            .find(|a| a.state == p::PlacementState::Failed as i32)
        {
            assert_eq!(failure.diagnostics[0].code, "invalid-artifact");
            break;
        }
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
    }
    stop.cancel();
    run.await.unwrap().unwrap();
}

/// The first failed search entry, once one has failed for good.
async fn failed(node: &Node) -> p::ArtifactReadiness {
    let mut changed = node.subscribe();
    loop {
        if let Some(a) = node.readiness().artifacts.into_iter().find(|a| {
            a.state == p::PlacementState::Failed as i32
                && a.diagnostics[0].message.ends_with("retries exhausted")
        }) {
            return a;
        }
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn a_storage_failure_is_terminal_until_new_authority() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 201, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let mut desired = snapshot(&node.identity, 1, Some(&output));
    assign(&node, desired.clone()).await.unwrap();
    let failure = failed(&node).await;
    assert_eq!(failure.diagnostics[0].code, "artifact-storage");
    assert_eq!(
        failure.diagnostics[0].message,
        "artifact storage unavailable; retries exhausted"
    );
    upload(local.as_ref(), &output).await;
    // The same placement under a newer set keeps its failure.
    desired.snapshot_revision = 2;
    assign(&node, desired).await.unwrap();
    assert_eq!(node.readiness().artifacts[0], failure);
    assign(&node, snapshot(&node.identity, 3, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    assert!(node.readiness().artifacts[0].diagnostics.is_empty());
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_shard_that_retains_more_than_it_declares_fails_permanently() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut output = build(root.path(), 202, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    for (a, _) in &mut output.artifacts {
        if a.kind() == ArtifactKind::Shard {
            *a = declaring(a, 1);
        }
    }
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let mut changed = node.subscribe();
    let failure = loop {
        if let Some(a) = node
            .readiness()
            .artifacts
            .into_iter()
            .find(|a| a.state == p::PlacementState::Failed as i32)
        {
            break a;
        }
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
    };
    assert_eq!(failure.diagnostics[0].code, "load-memory-estimate");
    assert_eq!(
        failure.diagnostics[0].message,
        "load memory estimate exceeded; permanent"
    );
    assert_eq!(node.activity().0, 0);
    stop.cancel();
    run.await.unwrap().unwrap();
}
