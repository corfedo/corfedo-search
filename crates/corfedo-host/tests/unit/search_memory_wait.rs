//! A load whose charge other owners' memory leaves no room for waits in the queue.
use super::test_support::*;
use super::*;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_load_that_other_owners_leave_no_room_for_waits_without_using_attempts() {
    let root = tempfile::tempdir().unwrap();
    let local =
        Arc::new(corfedo_storage::LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 208, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([(
            "local".into(),
            local as Arc<dyn corfedo_storage::ArtifactStorage>,
        )]),
    )
    .unwrap();
    assign(&node, snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    // Another owner holds all memory but the shard load's charge less 64 bytes, so the load
    // waits for it in the queue.
    let task = || {
        node.state
            .lock()
            .unwrap()
            .tasks
            .values()
            .next()
            .cloned()
            .unwrap()
    };
    let usage = node.memory.usage();
    let held = node
        .memory
        .reserve(
            usage.capacity - usage.used - memory::peak(&task()) + 64,
            MemoryClass::Loading,
        )
        .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let state = || node.readiness().artifacts[0].clone();
    let waiting = || {
        state().diagnostics.first().is_some_and(|d| {
            d.code == "load-memory-wait"
                && d.message == "waiting for memory held by other owners; retrying"
        })
    };
    let mut changed = node.subscribe();
    while !waiting() {
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
    }
    // Three attempts at the 20 ms retry delay would have failed well within this time.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline {
        assert!(waiting(), "{:?}", state());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(task().attempts, 0);
    drop(held);
    while state().state != p::PlacementState::Ready as i32 {
        assert_ne!(state().state, p::PlacementState::Failed as i32);
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
    }
    assert!(state().diagnostics.is_empty());
    stop.cancel();
    run.await.unwrap().unwrap();
}

fn shard(output: &corfedo_indexer::BuildOutput) -> ArtifactReference {
    output
        .artifacts
        .iter()
        .find(|(a, _)| a.kind() == ArtifactKind::Shard)
        .unwrap()
        .0
        .clone()
}

fn placement(node: &Node, id: ArtifactId) -> p::ArtifactReadiness {
    node.readiness()
        .artifacts
        .into_iter()
        .find(|r| r.artifact_id == id.as_uuid().as_bytes())
        .unwrap()
}

async fn until(node: &Node, mut done: impl FnMut() -> bool) {
    let mut changed = node.subscribe();
    while !done() {
        if tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .is_err()
        {
            panic!("no change within 10 s: {:?}", node.readiness());
        }
    }
}

async fn scheduled(node: &Arc<Node>) -> (CancellationToken, tokio::task::JoinHandle<Result<()>>) {
    let stop = CancellationToken::new();
    (stop.clone(), tokio::spawn(node.clone().run_scheduler(stop)))
}

#[tokio::test]
async fn a_load_that_retained_memory_leaves_no_room_for_waits_until_that_memory_is_freed() {
    let root = tempfile::tempdir().unwrap();
    let local =
        Arc::new(corfedo_storage::LocalFs::new("local", &root.path().join("objects")).unwrap());
    let small = build(root.path(), 431, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    let mut large = build(
        root.path(),
        432,
        &[("a.txt", &"x".repeat(64 * 1024))],
        128 * 1024,
    );
    // The large shard declares the small shard's module index rebuild, which loads may then use
    // beside the small shard.
    let rebuild = rebuild_envelope(&[&small]);
    for (a, _) in &mut large.artifacts {
        if a.kind() == ArtifactKind::Shard {
            *a = declaring(a, rebuild);
        }
    }
    upload(local.as_ref(), &small).await;
    upload(local.as_ref(), &large).await;
    // The small shard keeps its placement of revision 1 beside the large one.
    let both = |node: &Node| {
        let mut both = snapshot(&node.identity, 2, Some(&large));
        both.search
            .extend(snapshot(&node.identity, 1, Some(&small)).search);
        both
    };
    // A probe node measures what the loaded small shard and its module index retain, at most
    // what the shard declares and the index's base slack.
    let retained = {
        let probe = root.path().join("probe");
        std::fs::create_dir_all(&probe).unwrap();
        let node = Node::open(
            node_config(&probe),
            BTreeMap::from([(
                "local".into(),
                local.clone() as Arc<dyn corfedo_storage::ArtifactStorage>,
            )]),
        )
        .unwrap();
        node.reconcile(snapshot(&node.identity, 1, Some(&small)))
            .await
            .unwrap();
        let (stop, run) = scheduled(&node).await;
        ready(&node).await;
        stop.cancel();
        run.await.unwrap().unwrap();
        node.memory_usage().used
    };
    assert!(
        retained > 0
            && retained
                <= shard(&small).resident_bytes()
                    + corfedo_discovery::index::MODULE_INDEX_BASE_BYTES
    );
    // Loads may use what the small shard retains and the large shard's charge, less one byte.
    let peak = shard(&large).resident_bytes() + corfedo_shard::SHARD_LOAD_BYTES;
    let mut config = node_config(root.path());
    managing(&mut config, retained + peak - 1);
    let (storage, mut downloads) = GateStorage::new(local, None);
    let node = Node::open(
        config,
        BTreeMap::from([(
            "local".into(),
            storage.clone() as Arc<dyn corfedo_storage::ArtifactStorage>,
        )]),
    )
    .unwrap();
    node.reconcile(snapshot(&node.identity, 1, Some(&small)))
        .await
        .unwrap();
    let (stop, run) = scheduled(&node).await;
    ready(&node).await;
    storage.downloads.store(true, Ordering::SeqCst);
    node.reconcile(both(&node)).await.unwrap();
    let large_id = shard(&large).id();
    until(&node, || {
        placement(&node, large_id)
            .diagnostics
            .first()
            .is_some_and(|d| d.code == "load-memory-capacity")
    })
    .await;
    // The load stays failed and is not attempted while the installed shard declares the memory.
    let deadline = tokio::time::Instant::now()
        + 10 * Duration::from_millis(node.config.common.retry_ms.into());
    while tokio::time::Instant::now() < deadline {
        let large = placement(&node, large_id);
        assert_eq!(large.state, p::PlacementState::Failed as i32, "{large:?}");
        assert_eq!(
            large.diagnostics[0].message,
            "load exceeds local memory capacity; waiting for loaded data to free memory"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(downloads.try_recv().is_err(), "no download while it waits");
    // Removing the small shard frees what it declares; the large shard then loads without a new
    // snapshot.
    let mut only = snapshot(&node.identity, 3, None);
    only.search = both(&node)
        .search
        .into_iter()
        .filter(|p| {
            ArtifactReference::try_from(p.artifact.as_ref().unwrap())
                .unwrap()
                .id()
                == large_id
        })
        .collect();
    node.reconcile(only).await.unwrap();
    let download = tokio::time::timeout(Duration::from_secs(10), downloads.recv())
        .await
        .expect("the large shard loads once memory is freed");
    assert_eq!(download.unwrap().id(), large_id);
    storage.gate.add_permits(16);
    until(&node, || {
        placement(&node, large_id).state == p::PlacementState::Ready as i32
    })
    .await;
    assert_eq!(
        node.state.lock().unwrap().tasks[&Key::Shard(large_id)].attempts,
        1
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}
