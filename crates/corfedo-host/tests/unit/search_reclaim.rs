//! Compaction selects merges within the reserve, skips refused work and reclaims the segments of
//! removed shards when a load waits for memory.
use super::super::test_support::*;
use super::super::*;
use super::*;

fn files(prefix: &str) -> Vec<(String, String)> {
    (0..6)
        .map(|i| {
            (
                format!("{prefix}{i}.rs"),
                format!("pub fn {prefix}{i}() {{}}"),
            )
        })
        .collect()
}

fn built(root: &std::path::Path, id: u128, prefix: &str) -> corfedo_indexer::BuildOutput {
    let files = files(prefix);
    let files: Vec<_> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    build(root, id, &files, 300)
}

/// The search placements of both builds, at revision 1.
fn both(
    node: &Node,
    revision: u64,
    a: &corfedo_indexer::BuildOutput,
    b: &corfedo_indexer::BuildOutput,
) -> p::AssignmentSnapshot {
    let mut both = snapshot(&node.identity, revision, Some(a));
    both.search
        .extend(snapshot(&node.identity, 1, Some(b)).search);
    for p in &mut both.search {
        p.assignment_revision = 1;
    }
    both
}

async fn open(
    root: &std::path::Path,
    config: SearchConfig,
    outputs: &[&corfedo_indexer::BuildOutput],
) -> Arc<Node> {
    let local = Arc::new(corfedo_storage::LocalFs::new("local", &root.join("objects")).unwrap());
    for output in outputs {
        upload(local.as_ref(), output).await;
    }
    Node::open(
        config,
        BTreeMap::from([(
            "local".into(),
            local as Arc<dyn corfedo_storage::ArtifactStorage>,
        )]),
    )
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

fn index(node: &Node) -> Superindex {
    node.search()
        .registry()
        .snapshot(TENANT.parse().unwrap())
        .superindex()
        .clone()
}

#[tokio::test]
async fn merges_stay_within_the_cap_and_refused_inputs_are_not_selected_again() {
    let root = tempfile::tempdir().unwrap();
    let a = built(root.path(), 61, "alpha");
    let b = built(root.path(), 62, "beta");
    let mut config = node_config(root.path());
    // The compactor's first pass runs before any shard loads, the next one a minute later.
    config.compaction_ms = 60_000;
    let node = open(root.path(), config, &[&a, &b]).await;
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    let index = index(&node);
    assert_eq!(index.segment_count(), 12);
    let mut refused = Refused::default();
    let threads = node.compaction_threads();
    assert_eq!(
        tiered_merge(&index, threads, u64::MAX, &refused)
            .unwrap()
            .len(),
        12
    );
    // The cap applies to what a merge of the inputs reserves: its scratch and what their keys
    // take merged.
    let mut sorted = index.segments().to_vec();
    sorted.sort_by_key(|s| s.merge_bytes());
    let cap = index.merge_reservation_bytes(&sorted[..3], threads, u64::MAX);
    let inputs = tiered_merge(&index, threads, cap, &refused).unwrap();
    assert!((3..12).contains(&inputs.len()), "{}", inputs.len());
    assert!(index.merge_reservation_bytes(&inputs, threads, cap) <= cap);
    refused.insert(&inputs);
    assert!(tiered_merge(&index, threads, cap, &refused).is_none());
    // A refused set is forgotten once one of its segments is gone.
    let mut changed = index.clone();
    changed.remove(inputs[0].shard_ordinals()[0]).unwrap();
    refused.retain(&index);
    assert!(tiered_merge(&index, threads, cap, &refused).is_none());
    refused.retain(&changed);
    assert!(refused.0.is_empty());
    assert!(tiered_merge(&changed, threads, cap, &refused).is_some());
    stop.cancel();
    run.await.unwrap().unwrap();
}

/// A node whose tenant has segments of removed shards and whose next load, of build `c`, waits
/// for memory another owner holds; `reconcile` of `with_c` starts that load.
struct Reclaim {
    node: Arc<Node>,
    stop: CancellationToken,
    run: tokio::task::JoinHandle<anyhow::Result<()>>,
    held: MemoryCharge,
    with_c: p::AssignmentSnapshot,
    c: ArtifactId,
}

async fn reclaim(root: &std::path::Path) -> Reclaim {
    let a = built(root, 63, "alpha");
    let b = built(root, 64, "beta");
    let c = build(root, 65, &[("c.rs", "pub fn gamma() {}")], 4096);
    let node = open(root, node_config(root), &[&a, &b, &c]).await;
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    // The eight smallest of twelve one-shard segments merge, so one segment holds shards of both
    // builds.
    until(&node, || index(&node).segment_count() <= 5).await;
    let mut only_a = snapshot(&node.identity, 2, Some(&a));
    for p in &mut only_a.search {
        p.assignment_revision = 1;
    }
    node.reconcile(only_a.clone()).await.unwrap();
    // The module index rebuild after the withdrawal ends before the memory the load needs is
    // measured.
    indexed(&node, &[build_pin(&a)]).await;
    assert!(partly_dead(&index(&node)));
    // Another owner holds the memory the next load needs, so it waits.
    let peak = memory::peak(&Task {
        references: vec![shard_of(&c)],
        ..node
            .state
            .lock()
            .unwrap()
            .tasks
            .values()
            .next()
            .unwrap()
            .clone()
    });
    let usage = node.memory.usage();
    let managed = node.config.managed_memory_bytes();
    let held = node
        .memory
        .reserve(managed - usage.used - peak + 1, MemoryClass::Loading)
        .unwrap();
    let mut with_c = only_a;
    with_c.snapshot_revision = 3;
    with_c
        .search
        .extend(snapshot(&node.identity, 3, Some(&c)).search);
    Reclaim {
        node,
        stop,
        run,
        held,
        with_c,
        c: shard_of(&c).id(),
    }
}

fn partly_dead(index: &Superindex) -> bool {
    index
        .segments()
        .iter()
        .any(|s| index.live_shards(s) < s.shard_ordinals().len())
}

/// Every free compute slot.
fn take_slots(node: &Node) -> Vec<tokio::sync::OwnedSemaphorePermit> {
    std::iter::from_fn(|| node.compute.try_acquire_slot()).collect()
}

#[tokio::test]
async fn a_load_that_waits_for_memory_reclaims_the_segments_of_removed_shards() {
    let root = tempfile::tempdir().unwrap();
    let Reclaim {
        node,
        stop,
        run,
        held,
        with_c,
        c,
    } = reclaim(root.path()).await;
    // Requests hold every compute slot: the rewrite waits in line for one.
    let mut slots = take_slots(&node);
    node.reconcile(with_c).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(partly_dead(&index(&node)));
    // One free slot is enough.
    slots.pop();
    until(&node, || !partly_dead(&index(&node))).await;
    // Rewrites keep the removed ordinals; a full compaction would have renumbered them.
    assert!(index(&node).ordinal_universe() as usize > index(&node).len());
    let state = |node: &Node| {
        node.readiness()
            .artifacts
            .into_iter()
            .find(|r| r.artifact_id == c.as_uuid().as_bytes())
            .unwrap()
    };
    assert_ne!(state(&node).state, p::PlacementState::Ready as i32);
    drop(held);
    until(&node, || {
        state(&node).state == p::PlacementState::Ready as i32
    })
    .await;
    drop(slots);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_rewrite_waiting_for_a_compute_slot_stops_with_the_scheduler() {
    let root = tempfile::tempdir().unwrap();
    let Reclaim {
        node,
        stop,
        run,
        held,
        with_c,
        ..
    } = reclaim(root.path()).await;
    let slots = take_slots(&node);
    node.reconcile(with_c).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(partly_dead(&index(&node)));
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the scheduler stops while requests hold every slot")
        .unwrap()
        .unwrap();
    drop((slots, held));
}

#[tokio::test]
async fn background_compaction_runs_only_on_a_free_compute_slot() {
    let root = tempfile::tempdir().unwrap();
    let a = built(root.path(), 66, "alpha");
    let b = built(root.path(), 67, "beta");
    let node = open(root.path(), node_config(root.path()), &[&a, &b]).await;
    let slots = take_slots(&node);
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(index(&node).segment_count(), 12);
    drop(slots);
    until(&node, || index(&node).segment_count() <= 5).await;
    stop.cancel();
    run.await.unwrap().unwrap();
}

fn shard_of(output: &corfedo_indexer::BuildOutput) -> ArtifactReference {
    output
        .artifacts
        .iter()
        .find(|(a, _)| a.kind() == ArtifactKind::Shard)
        .unwrap()
        .0
        .clone()
}
