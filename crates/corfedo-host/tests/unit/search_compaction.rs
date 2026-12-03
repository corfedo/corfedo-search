//! Compaction selects merges within the overlap pool and the segment cap, skips refused work,
//! compacts a tenant once its first loads end and reclaims the segments of removed shards when a
//! load waits for memory.
use super::super::test_support::*;
use super::super::*;
use super::*;
use corfedo_discovery::index::DiscoverySnapshot;
use corfedo_search::superindex::CompactionError;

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
    // The compactor checks once a minute, and the overlap pool it would use is held, so it
    // defers what it selects.
    config.compaction_ms = 60_000;
    let node = open(root.path(), config, &[&a, &b]).await;
    let _held = (node.overlap)
        .reserve(node.overlap.usage().capacity, MemoryClass::Building)
        .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    let index = index(&node);
    assert_eq!(index.segment_count(), 12);
    let mut refused = Refused::default();
    let threads = node.compaction_threads();
    let within = |cap: u64| {
        let index = &index;
        move |inputs: &[Segment]| index.merge_reservation_bytes(inputs, threads, cap) <= cap
    };
    // The twelve one-shard segments are of one tier of merged bytes.
    let tiers: BTreeSet<_> = index
        .segments()
        .iter()
        .map(|s| s.merge_bytes().ilog(MERGE_FACTOR))
        .collect();
    assert_eq!(tiers.len(), 1);
    assert_eq!(
        tiered_merge(&index, &within(u64::MAX), &refused)
            .unwrap()
            .len(),
        12
    );
    // The cap applies to what a merge of the inputs reserves: its scratch and what their keys
    // take merged.
    let mut sorted = index.segments().to_vec();
    sorted.sort_by_key(|s| s.merge_bytes());
    let cap = index.merge_reservation_bytes(&sorted[..3], threads, u64::MAX);
    let inputs = tiered_merge(&index, &within(cap), &refused).unwrap();
    assert!((3..12).contains(&inputs.len()), "{}", inputs.len());
    assert!(index.merge_reservation_bytes(&inputs, threads, cap) <= cap);
    // A refused set is not selected again; the longest shorter prefix is.
    refused.insert(&index, &inputs);
    let shorter = tiered_merge(&index, &within(cap), &refused).unwrap();
    assert_eq!(shorter.len(), inputs.len() - 1);
    assert!(
        shorter
            .iter()
            .all(|s| inputs.iter().any(|i| i.id() == s.id()))
    );
    // A refused set is forgotten once one of its segments is gone.
    let mut changed = index.clone();
    changed.remove(inputs[0].shard_ordinals()[0]).unwrap();
    refused.retain(&index);
    assert_eq!(refused.0.len(), 1);
    refused.retain(&changed);
    assert!(refused.0.is_empty());
    let fits = |inputs: &[Segment]| changed.merge_reservation_bytes(inputs, threads, cap) <= cap;
    assert!(tiered_merge(&changed, &fits, &refused).is_some());
    // A refused set is forgotten once one of its segments loses shards.
    let three = index.segments()[..3].to_vec();
    let merged = (index.merge(&three, u64::MAX, &Overlap::unlimited(), 1))
        .unwrap()
        .unwrap();
    let merged = index.replace(&three, vec![merged]).unwrap();
    let segment = merged.segments()[0].clone();
    assert_eq!(merged.live_shards(&segment), 3);
    refused.insert(&merged, std::slice::from_ref(&segment));
    let mut fewer = merged.clone();
    fewer.remove(segment.shard_ordinals()[0]).unwrap();
    refused.retain(&merged);
    assert!(refused.contains(std::slice::from_ref(&segment)));
    refused.retain(&fewer);
    assert!(!refused.contains(std::slice::from_ref(&segment)));
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn while_shards_change_a_segment_of_which_a_quarter_is_removed_is_rewritten() {
    let root = tempfile::tempdir().unwrap();
    let a = built(root.path(), 63, "alpha");
    let b = built(root.path(), 64, "beta");
    let mut config = node_config(root.path());
    config.compaction_ms = 60_000;
    let node = open(root.path(), config, &[&a, &b]).await;
    let _held = (node.overlap)
        .reserve(node.overlap.usage().capacity, MemoryClass::Building)
        .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    let index = index(&node);
    // No merge fits, so only a rewrite can be selected while the shards change.
    let none = |_: &[Segment]| false;
    let mut refused = Refused::default();
    let merged_of = |count: usize| {
        let inputs = index.segments()[..count].to_vec();
        let merged = (index.merge(&inputs, u64::MAX, &Overlap::unlimited(), 1))
            .unwrap()
            .unwrap();
        let merged = index.replace(&inputs, vec![merged]).unwrap();
        let segment = merged.segments()[0].clone();
        assert_eq!(merged.live_shards(&segment), count);
        (merged, segment)
    };
    let (merged, segment) = merged_of(4);
    assert!(select(&merged, false, &none, &refused).is_none());
    // One of four shards removed: the segment is rewritten without waiting for a quiet set.
    let mut fewer = merged.clone();
    fewer.remove(segment.shard_ordinals()[0]).unwrap();
    match select(&fewer, false, &none, &refused) {
        Some((Kind::Rewrite, Work::Rewrite(s))) => assert_eq!(s.id(), segment.id()),
        _ => panic!("a rewrite of the segment"),
    }
    // A refused rewrite is not selected again.
    refused.insert(&fewer, std::slice::from_ref(&segment));
    assert!(select(&fewer, false, &none, &refused).is_none());
    // One of five removed stays below the share until the set is quiet.
    let refused = Refused::default();
    let (merged, segment) = merged_of(5);
    let mut fewer = merged.clone();
    fewer.remove(segment.shard_ordinals()[0]).unwrap();
    assert!(select(&fewer, false, &none, &refused).is_none());
    assert!(matches!(
        select(&fewer, true, &none, &refused),
        Some((Kind::Rewrite, Work::Rewrite(_)))
    ));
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
    // One small shard, and six large ones that are removed later; their declared names make
    // their build's module evidence outweigh what the small build declares for its own.
    let a = build(root, 63, &[("a.rs", "pub fn alpha() {}")], 300);
    let words: Vec<String> = (0..6)
        .map(|i| {
            let text: Vec<_> = (0..60).map(|w| format!("beta{i}x{w}")).collect();
            let names: Vec<_> = (0..60)
                .map(|w| format!("pub fn gamma{i}y{w}() {{}}"))
                .collect();
            format!(
                "pub fn beta{i}() {{ {} }}\n{}",
                text.join(" + "),
                names.join("\n")
            )
        })
        .collect();
    let files: Vec<_> = (0..6).map(|i| (format!("b{i}.rs"), &words[i])).collect();
    let files: Vec<_> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let b = build(root, 64, &files, 4096);
    let c = build(root, 65, &[("c.rs", "pub fn gamma() {}")], 4096);
    // The compactor runs only when woken: when the first loads end and when a load waits for
    // memory. On its interval it would rewrite the segments of the withdrawn shards while the
    // tenant's shards change, before a load waits.
    let mut config = node_config(root);
    config.compaction_ms = 60_000;
    let node = open(root, config, &[&a, &b, &c]).await;
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    // The first loads end, and their one-shard segments and one-build module segments each
    // merge into one segment.
    until(&node, || {
        index(&node).segment_count() == 1 && modules(&node).segment_count() == 1
    })
    .await;
    let mut only_a = snapshot(&node.identity, 2, Some(&a));
    for p in &mut only_a.search {
        p.assignment_revision = 1;
    }
    node.reconcile(only_a.clone()).await.unwrap();
    // The withdrawal is in the module index, and a compaction pass that still held the
    // withdrawn build's reader has released it before the memory the load needs is measured.
    indexed(&node, &[build_pin(&a)]).await;
    let reader = (node.search().registry().snapshot(TENANT.parse().unwrap()))
        .loaded_shard(shard_of(&a).id())
        .unwrap()
        .reader
        .memory_charge_bytes()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while node.memory.usage().classes[MemoryClass::Reader as usize] > reader {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the withdrawn build's readers are released");
    // The removed shards' postings outweigh what the remaining shard declares.
    let index_a = index(&node);
    assert!(partly_dead(&index_a));
    assert!(index_a.segments().iter().any(|s| index_a.overhang(s) > 0));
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

fn modules(node: &Node) -> DiscoverySnapshot {
    node.state.lock().unwrap().modules[&TENANT.parse().unwrap()]
        .index
        .clone()
}

/// Whether a module segment holds a build that is no longer loaded.
fn modules_partly_dead(index: &DiscoverySnapshot) -> bool {
    index
        .segments()
        .iter()
        .any(|s| index.live_builds(s) < index.segment_builds(s))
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
    // One free slot is enough; the rewrite does not wait for a quiet shard set.
    slots.pop();
    let freed = std::time::Instant::now();
    until(&node, || !partly_dead(&index(&node))).await;
    assert!(freed.elapsed() < QUIET_COMPACTION / 2);
    // Compactions keep the removed ordinals; only installs and removals renumber them.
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

#[tokio::test]
async fn a_tenant_compacts_into_one_segment_once_its_first_loads_end_also_when_one_fails() {
    let root = tempfile::tempdir().unwrap();
    let a = built(root.path(), 68, "alpha");
    let b = built(root.path(), 69, "beta");
    // The third build is never uploaded, so its load fails for good after its retries.
    let c = build(root.path(), 70, &[("c.rs", "pub fn gamma() {}")], 4096);
    let node = open(root.path(), node_config(root.path()), &[&a, &b]).await;
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let started = std::time::Instant::now();
    let mut all = both(&node, 1, &a, &b);
    all.search
        .extend(snapshot(&node.identity, 1, Some(&c)).search);
    for p in &mut all.search {
        p.assignment_revision = 1;
    }
    node.reconcile(all).await.unwrap();
    let c_id = shard_of(&c).id();
    let failed = |node: &Node| {
        node.readiness().artifacts.iter().any(|r| {
            r.artifact_id == c_id.as_uuid().as_bytes()
                && r.state == p::PlacementState::Failed as i32
        })
    };
    until(&node, || failed(&node) && index(&node).segment_count() == 1).await;
    assert_eq!(index(&node).len(), 12);
    // Without waiting for a quiet shard set.
    assert!(started.elapsed() < QUIET_COMPACTION);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_tenant_larger_than_the_segment_cap_keeps_bounded_segments() {
    let root = tempfile::tempdir().unwrap();
    let a = built(root.path(), 71, "alpha");
    let b = built(root.path(), 72, "beta");
    let mut config = node_config(root.path());
    // The compactor checks once a minute, and the overlap pool it would use is held, so it
    // defers what it selects.
    config.compaction_ms = 60_000;
    let node = open(root.path(), config, &[&a, &b]).await;
    let _held = (node.overlap)
        .reserve(node.overlap.usage().capacity, MemoryClass::Building)
        .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    ready(&node).await;
    let tenant: TenantId = TENANT.parse().unwrap();
    let registry = node.registry();
    let threads = node.compaction_threads();
    // A cap of a third of the tenant's compacted superindex.
    let all = index(&node);
    let compacted = all
        .merge(all.segments(), u64::MAX, &Overlap::unlimited(), threads)
        .unwrap()
        .unwrap()
        .segment()
        .memory_charge_bytes();
    let cap = compacted / 3;
    let overlap = Overlap::new(MemoryBudget::new(1 << 30), cap);
    let mut refused = Refused::default();
    let mut merges = 0;
    loop {
        let base = registry.snapshot(tenant);
        let index = base.superindex();
        let fits = |inputs: &[Segment]| inputs.iter().map(Segment::merge_bytes).sum::<u64>() <= cap;
        let Some(inputs) = smallest(index, &fits, &refused) else {
            break;
        };
        let prepared = ShardRegistry::prepare_compaction(
            &base,
            Compaction::Merge(inputs.clone()),
            &overlap,
            threads,
        );
        match prepared {
            Ok(prepared) => {
                let committed = registry.commit_compaction(tenant, prepared.unwrap());
                if committed.unwrap() != Committed::Applied {
                    refused.insert(index, &inputs);
                }
            }
            Err(error) => {
                assert_eq!(error, CompactionError::OverCap);
                refused.insert(index, &inputs);
            }
        }
        merges += 1;
        assert!(merges < 32);
    }
    let index = index(&node);
    assert_eq!(index.len(), 12);
    assert!(index.segment_count() >= 3);
    // Every merged segment stays within the cap, and no two segments fit together.
    assert!(
        index
            .segments()
            .iter()
            .all(|s| s.is_single() || s.memory_charge_bytes() <= cap)
    );
    let mut bytes: Vec<u64> = index.segments().iter().map(Segment::merge_bytes).collect();
    bytes.sort();
    assert!(bytes[0] + bytes[1] > cap);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_tenant_compacts_as_soon_as_its_first_loads_end_between_two_checks() {
    let root = tempfile::tempdir().unwrap();
    let a = built(root.path(), 73, "alpha");
    let b = built(root.path(), 74, "beta");
    let mut config = node_config(root.path());
    // The compactor checks before any shard loads and then once a minute; the end of the first
    // loads wakes it.
    config.compaction_ms = 60_000;
    let node = open(root.path(), config, &[&a, &b]).await;
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let started = std::time::Instant::now();
    node.reconcile(both(&node, 1, &a, &b)).await.unwrap();
    until(&node, || {
        let index = index(&node);
        index.len() == 12 && index.segment_count() == 1
    })
    .await;
    assert!(started.elapsed() < QUIET_COMPACTION);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reclaim_rewrites_module_segments_only_when_the_superindex_frees_nothing() {
    let root = tempfile::tempdir().unwrap();
    let Reclaim {
        node,
        stop,
        run,
        held,
        ..
    } = reclaim(root.path()).await;
    // Without the compactor, each reclaim below is the only work.
    stop.cancel();
    run.await.unwrap().unwrap();
    let tenant: TenantId = TENANT.parse().unwrap();
    let modules_before = modules(&node);
    assert!(partly_dead(&index(&node)) && modules_partly_dead(&modules_before));
    assert!((modules_before.segments().iter()).any(|s| modules_before.overhang(s) > 0));
    drop(modules_before);
    let reclaim = |node: &Arc<Node>| {
        let node = node.clone();
        tokio::task::spawn_blocking(move || {
            let (mut refused, mut module_refused) = (Refused::default(), Refused::default());
            node.reclaim_segments(
                &CancellationToken::new(),
                tenant,
                &mut refused,
                &mut module_refused,
            );
        })
    };
    // The superindex frees memory; the module segments wait for the next reclaim.
    reclaim(&node).await.unwrap();
    assert!(!partly_dead(&index(&node)));
    assert!(modules_partly_dead(&modules(&node)));
    // Once the superindex has nothing to free, the module segments are rewritten.
    reclaim(&node).await.unwrap();
    let after = modules(&node);
    assert!(!modules_partly_dead(&after));
    assert_eq!(after.builds().len(), 1);
    drop(held);
}
