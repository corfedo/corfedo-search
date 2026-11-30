#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_model::*;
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
async fn peak_order_precedes_artifact_id_order() {
    use corfedo_shard::{ArtifactHeader, FORMAT_VERSION, FileInput, encode_shard};
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut references = vec![];
    for (i, size) in [10, 65536].into_iter().enumerate() {
        let id = uuid::Uuid::from_u128(i as u128 + 1)
            .to_string()
            .parse()
            .unwrap();
        let header = ArtifactHeader {
            content: content(420, &"a".repeat(40)),
            artifact_id: id,
            kind: ArtifactKind::Shard,
            partition: Some(Partition::new(i as u32, 2).unwrap()),
        };
        let records = if i == 0 {
            br#"{"repository_name":"acme/memory","modules":[]}"#.to_vec()
        } else {
            vec![]
        };
        // Partition 0 declares twice the module share of its records, as the indexer does.
        let modules = if i == 0 {
            2 * corfedo_discovery::index::module_records_resident_bytes(&records).unwrap()
        } else {
            0
        };
        let bytes = encode_shard(
            &header,
            vec![FileInput {
                path: RepositoryPath::new(format!("{i}.txt")).unwrap(),
                language: "text".into(),
                content: varied_text(size).into_bytes(),
                symbols: vec![],
                class: Default::default(),
            }],
            records,
        )
        .unwrap();
        let reference = ArtifactReference::new(
            id,
            header.content,
            ArtifactKind::Shard,
            ArtifactFormatVersion::new(FORMAT_VERSION).unwrap(),
            header.partition,
            Sha256::digest(&bytes).into(),
            bytes.len() as u64,
            StorageLocation::new(
                "local".into(),
                StorageKey::new(format!("memory/{i}")).unwrap(),
            )
            .unwrap(),
            corfedo_shard::shard_resident_bytes(&bytes).unwrap() + modules,
        )
        .unwrap();
        let file = root.path().join(format!("{i}.shard"));
        std::fs::write(&file, bytes).unwrap();
        local.publish(&file, &reference).await.unwrap();
        references.push(reference);
    }
    assert!(references[0].id() < references[1].id());
    assert!(references[0].resident_bytes() < references[1].resident_bytes());
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let mut config = node_config(root.path());
    config.loads = 1;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let mut desired = snapshot(&node.identity, 1, None);
    desired.search = references
        .iter()
        .map(|a| p::SearchPlacement {
            artifact: Some(a.into()),
            assignment_revision: 1,
        })
        .collect();
    assign(&node, desired).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.id(), references[1].id());
    store.gate.add_permits(1);
    let second = tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.id(), references[0].id());
    store.gate.add_permits(1);
    ready(&node).await;
    stop.cancel();
    run.await.unwrap().unwrap();
}

async fn diagnostic(node: &Node, code: &str) {
    let mut changed = node.subscribe();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let r = node.readiness();
            if r.artifacts
                .iter()
                .any(|a| a.diagnostics.iter().any(|d| d.code == code))
            {
                return;
            }
            changed.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn over_capacity_is_terminal_before_download_and_new_authority_can_recover() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut large = build(
        root.path(),
        400,
        &[("a.txt", &varied_text(256 * 1024))],
        512 * 1024,
    );
    let small = build(root.path(), 401, &[("a.txt", "small")], 4096);
    // Loads may use the small shard's charge beside a module index and a rebuild of it, and less
    // than the large shard's charge.
    let managed = shard_peak(&small)
        + rebuild_envelope(&[&small])
        + corfedo_discovery::index::MODULE_INDEX_BASE_BYTES;
    for (a, _) in &mut large.artifacts {
        if a.kind() == ArtifactKind::Shard {
            *a = declaring(a, managed);
        }
    }
    let mut config = node_config(root.path());
    managing(&mut config, managed);
    upload(local.as_ref(), &large).await;
    upload(local.as_ref(), &small).await;
    let (store, mut entered) = GateStorage::new(local, None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&large)))
        .await
        .unwrap();
    diagnostic(&node, "load-memory-capacity").await;
    assert!(entered.try_recv().is_err());
    // The refused load holds nothing; the tenant's first index, of no builds, its base slack.
    indexed(&node, &[]).await;
    assert_eq!(
        node.memory_usage().used,
        corfedo_discovery::index::MODULE_INDEX_BASE_BYTES
    );
    assert_eq!(
        node.readiness().artifacts[0].state,
        p::PlacementState::Failed as i32
    );
    assign(&node, snapshot(&node.identity, 2, Some(&small)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    store.gate.add_permits(1);
    ready(&node).await;
    assert!(node.memory_usage().classes[MemoryClass::Reader as usize] > 0);
    assert!(node.memory_usage().peak <= node.memory_usage().capacity);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn cancelled_inflight_owner_blocks_replacement_without_restarting_downloads() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut first = build(root.path(), 402, &[("a.txt", "first")], 4096);
    let second = build(root.path(), 403, &[("a.txt", "second")], 4096);
    // The first shard declares a module index rebuild and the second shard's charge beside its
    // own. Loads may use the first shard's charge, but not both.
    let declared = rebuild_envelope(&[&second]) + shard_peak(&second);
    for (a, _) in &mut first.artifacts {
        if a.kind() == ArtifactKind::Shard {
            *a = declaring(a, declared);
        }
    }
    let mut config = node_config(root.path());
    managing(&mut config, shard_peak(&first) + shard_peak(&second) / 2);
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
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, snapshot(&node.identity, 1, Some(&first)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    let held = node.memory_usage().used;
    assign(&node, snapshot(&node.identity, 2, Some(&second)))
        .await
        .unwrap();
    diagnostic(&node, "load-memory-wait").await;
    assert_eq!(node.memory_usage().used, held);
    assert!(entered.try_recv().is_err());
    store.gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    store.gate.add_permits(1);
    ready(&node).await;
    assert!(entered.try_recv().is_err());
    // The module index of the second build holds its module share and the base slack.
    indexed(&node, &[build_pin(&second)]).await;
    let old = node.search().registry().snapshot(TENANT.parse().unwrap());
    assert_eq!(
        node.memory_usage().classes[MemoryClass::Modules as usize],
        2 * module_share(&second).1 + corfedo_discovery::index::MODULE_INDEX_BASE_BYTES
    );
    assign(&node, snapshot(&node.identity, 3, None))
        .await
        .unwrap();
    assert!(node.memory_usage().used > 0);
    assert_eq!(
        node.memory_usage().classes[MemoryClass::Loading as usize],
        0
    );
    drop(old);
    assert_eq!(node.memory_usage().used, 0);
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(node.memory_usage().classes[MemoryClass::Reader as usize], 0);
    assert!(node.memory_usage().peak <= node.memory_usage().capacity);
}
