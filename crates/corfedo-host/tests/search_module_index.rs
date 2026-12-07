//! A search node keeps one module index per tenant of the one-build segments of its loaded
//! partition 0s: an install or a withdrawal is published at once, one partition 0 per repository
//! is ranked, the first index is in service when the tenant's first loads end, and compactions
//! merge the segments within what the partition 0s declare.
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_discovery::{ModuleQuery, ModuleRanking, index::DiscoverySnapshot};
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

struct Fixture {
    root: tempfile::TempDir,
    local: Arc<LocalFs>,
    node: Arc<Node>,
    stop: CancellationToken,
    run: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Fixture {
    async fn start(configure: impl FnOnce(&mut corfedo_runtime::SearchConfig)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
        let mut config = node_config(root.path());
        configure(&mut config);
        let node = Node::open(
            config,
            BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]),
        )
        .unwrap();
        let stop = CancellationToken::new();
        let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
        Self {
            root,
            local,
            node,
            stop,
            run,
        }
    }

    /// A shard of `build` of `repository` with a module per path.
    async fn shard(&self, repository: u64, build: u128, paths: &[&str]) -> ArtifactReference {
        let section = module_section(repository, &format!("acme/repository-{repository}"), paths);
        module_shard(
            self.root.path(),
            &self.local,
            repository,
            build,
            &section,
            None,
        )
        .await
    }

    async fn assign(&self, revision: u64, shards: &[(&ArtifactReference, u64)]) {
        assign(&self.node, placed(&self.node.identity, revision, shards))
            .await
            .unwrap();
    }

    async fn stop(self) {
        self.stop.cancel();
        self.run.await.unwrap().unwrap();
    }
}

fn pin_of(a: &ArtifactReference) -> BuildPin {
    BuildPin::from(a.content())
}

fn module_index_bytes(node: &Node) -> u64 {
    node.memory_usage().classes[MemoryClass::Modules as usize]
}

/// The module share a partition 0 declares beside its reader and superindex share.
fn share(a: &ArtifactReference, root: &std::path::Path) -> u64 {
    let bytes = std::fs::read(root.join(format!("{}.shard", a.id()))).unwrap();
    a.resident_bytes() - corfedo_shard::shard_resident_bytes(&bytes).unwrap()
}

/// The modules `index` ranks first for `text` over its chosen builds.
fn ranking(index: &DiscoverySnapshot, text: &str) -> ModuleRanking {
    let mut meter =
        WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
    index
        .pinned(index.tenant_id(), &index.builds())
        .unwrap()
        .rank(&ModuleQuery::new(text, false), &mut meter)
}

#[tokio::test]
async fn installs_and_withdrawals_are_published_at_once() {
    let f = Fixture::start(|_| {}).await;
    let tenant: TenantId = TENANT.parse().unwrap();
    let a = f.shard(42, 1, &["src", "src/auth"]).await;
    let b = f.shard(43, 2, &["lib"]).await;
    assert!(f.node.module_index(tenant).is_none());
    f.assign(1, &[(&a, 1)]).await;
    ready(&f.node).await;
    // The search service reads the index in service.
    let index = indexed(&f.node, &[pin_of(&a)]).await;
    assert_eq!(index.module_count(), 2);
    assert_eq!(
        index.catalog(),
        BTreeMap::from([(RepositoryId::new(42).unwrap(), "acme/repository-42".into())])
    );
    f.assign(2, &[(&a, 1), (&b, 2)]).await;
    let index = indexed(&f.node, &[pin_of(&a), pin_of(&b)]).await;
    assert_eq!(index.module_count(), 3);
    f.assign(3, &[(&b, 2)]).await;
    // The withdrawal is published with the set.
    assert_eq!(f.node.module_index(tenant).unwrap().builds(), [pin_of(&b)]);
    // A tenant without placements has no index.
    f.assign(4, &[]).await;
    assert!(f.node.module_index(tenant).is_none());
    f.stop().await;
}

#[tokio::test]
async fn the_partition_0_of_the_greatest_assignment_revision_then_build_is_chosen() {
    let f = Fixture::start(|_| {}).await;
    // Builds of repository 42: the one placed later has the smaller build id.
    let older = f.shard(42, 0x900, &["src"]).await;
    let later = f.shard(42, 0x100, &["src"]).await;
    f.assign(1, &[(&older, 1)]).await;
    indexed(&f.node, &[pin_of(&older)]).await;
    f.assign(2, &[(&older, 1), (&later, 2)]).await;
    indexed(&f.node, &[pin_of(&later)]).await;
    // Of two builds placed at one assignment revision, the greater build is chosen.
    let small = f.shard(42, 0x300, &["src"]).await;
    let great = f.shard(42, 0x400, &["src"]).await;
    f.assign(3, &[(&later, 2), (&small, 3), (&great, 3)]).await;
    indexed(&f.node, &[pin_of(&great)]).await;
    // A placement at a new assignment revision changes the choice without a reload.
    f.assign(4, &[(&later, 4), (&small, 3), (&great, 3)]).await;
    indexed(&f.node, &[pin_of(&later)]).await;
    ready(&f.node).await;
    f.stop().await;
}

#[tokio::test]
async fn a_corrupt_module_index_fails_its_partition_0_as_an_invalid_artifact() {
    let f = Fixture::start(|_| {}).await;
    let a = f.shard(42, 1, &["src"]).await;
    let valid = f.shard(43, 2, &["lib"]).await;
    // A module index of the greater assignment revision whose first module has a quality above
    // 1000: it opens, and admission finds the record broken.
    let section = module_section(43, "acme/repository-43", &["lib"]);
    let damage = |bytes: &mut Vec<u8>| {
        let (_, sections) = corfedo_shard::decode_sections(bytes).unwrap();
        let at = sections[corfedo_shard::layout::SECTION_MODULE_INDEX as usize - 1].start;
        let u32_at = |i: usize| u32::from_le_bytes(bytes[at + i..at + i + 4].try_into().unwrap());
        let quality = at + 80 + (u32_at(12) + u32_at(24)) as usize + 4;
        bytes[quality..quality + 2].copy_from_slice(&2000u16.to_le_bytes());
    };
    let partition = Partition::new(0, 1).unwrap();
    let corrupt = edited_shard(
        f.root.path(),
        &f.local,
        43,
        3,
        partition,
        &section,
        None,
        damage,
    )
    .await;
    f.assign(1, &[(&a, 1), (&valid, 1)]).await;
    indexed(&f.node, &[pin_of(&a), pin_of(&valid)]).await;
    f.assign(2, &[(&a, 1), (&valid, 1), (&corrupt, 2)]).await;
    until(&f.node, || {
        placement_state(&f.node, &corrupt).0 == p::PlacementState::Failed
    })
    .await;
    assert_eq!(
        placement_state(&f.node, &corrupt),
        (
            p::PlacementState::Failed,
            Some("invalid artifact; permanent".into())
        )
    );
    // The repository keeps the build that loaded.
    indexed(&f.node, &[pin_of(&a), pin_of(&valid)]).await;
    for shard in [&a, &valid] {
        assert_eq!(
            placement_state(&f.node, shard),
            (p::PlacementState::Ready, None)
        );
    }
    f.stop().await;
}

#[tokio::test]
async fn a_partition_0_that_declares_less_than_its_module_share_fails_alone() {
    let f = Fixture::start(|_| {}).await;
    let a = f.shard(42, 1, &["src"]).await;
    let section = module_section(43, "acme/repository-43", &["lib", "src"]);
    let declared = corfedo_shard::ModuleLayout::parse(&section)
        .unwrap()
        .share_bytes();
    let undeclared =
        module_shard(f.root.path(), &f.local, 43, 3, &section, Some(declared - 1)).await;
    f.assign(1, &[(&a, 1), (&undeclared, 1)]).await;
    until(&f.node, || {
        placement_state(&f.node, &undeclared).0 == p::PlacementState::Failed
    })
    .await;
    assert_eq!(
        placement_state(&f.node, &undeclared),
        (
            p::PlacementState::Failed,
            Some("load memory estimate exceeded; permanent".into())
        )
    );
    indexed(&f.node, &[pin_of(&a)]).await;
    until(&f.node, || {
        placement_state(&f.node, &a) == (p::PlacementState::Ready, None)
    })
    .await;
    f.stop().await;
}

#[tokio::test]
async fn the_first_module_index_is_in_service_when_the_first_loads_end_also_from_the_cache() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let shard = |repository: u64| {
        let section = module_section(
            repository,
            &format!("acme/repository-{repository}"),
            &["src"],
        );
        let (root, local) = (root.path().to_owned(), local.clone());
        let build = repository.into();
        async move { module_shard(&root, &local, repository, build, &section, None).await }
    };
    let (a, b) = (shard(42).await, shard(43).await);
    let tenant: TenantId = TENANT.parse().unwrap();
    for restart in [false, true] {
        if restart {
            // After the restart the shards load from the node's cache only.
            for shard in [&a, &b] {
                local.delete(shard.location().key()).await.unwrap();
            }
        }
        let (store, mut entered) = GateStorage::new(local.clone(), None);
        store.downloads.store(!restart, Ordering::SeqCst);
        let node = Node::open(
            node_config(root.path()),
            BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
        )
        .unwrap();
        let stop = CancellationToken::new();
        let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
        // The restart gets the set the node accepted last.
        assign(&node, placed(&node.identity, 1, &[(&a, 1), (&b, 1)]))
            .await
            .unwrap();
        if !restart {
            // One of the first loads ends: the other holds the index back.
            for _ in 0..2 {
                tokio::time::timeout(Duration::from_secs(10), entered.recv())
                    .await
                    .unwrap()
                    .unwrap();
            }
            store.gate.add_permits(1);
            until(&node, || {
                let snapshot = node.search().registry().snapshot(tenant);
                [&a, &b]
                    .iter()
                    .any(|s| snapshot.loaded_shard(s.id()).is_some())
            })
            .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(node.module_index(tenant).is_none());
            let states: Vec<_> = node
                .readiness()
                .artifacts
                .iter()
                .map(|r| r.state())
                .collect();
            assert_eq!(states, vec![p::PlacementState::Loading; 2]);
            store.gate.add_permits(1);
        }
        ready(&node).await;
        assert_eq!(
            node.module_index(tenant).unwrap().builds(),
            [pin_of(&a), pin_of(&b)]
        );
        stop.cancel();
        run.await.unwrap().unwrap();
        drop(node);
    }
}

#[tokio::test]
async fn module_shares_are_charged_once_and_compactions_keep_them_funded() {
    let f = Fixture::start(|_| {}).await;
    let tenant: TenantId = TENANT.parse().unwrap();
    let root = f.root.path().to_owned();
    let a = f.shard(42, 1, &["src", "src/auth", "tests"]).await;
    let b = f.shard(43, 2, &["lib", "lib/auth"]).await;
    let c = f.shard(44, 3, &["app"]).await;
    let (ka, kb, kc) = (share(&a, &root), share(&b, &root), share(&c, &root));
    assert!(ka > 0 && kb > 0 && kc > 0);
    // A loaded partition 0 keeps its module share beside its reader and superindex share.
    f.assign(1, &[(&a, 1)]).await;
    indexed(&f.node, &[pin_of(&a)]).await;
    assert_eq!(module_index_bytes(&f.node), ka);
    let snapshot = f.node.search().registry().snapshot(tenant);
    let shard = snapshot.loaded_shard(a.id()).unwrap();
    assert_eq!(
        snapshot.superindex().merge_bytes(),
        a.resident_bytes() - ka - shard.reader.memory_charge_bytes().unwrap()
    );
    drop(snapshot);
    // The segments of the later loads merge once their set is quiet, within what the partition
    // 0s declare; the rankings stay the same.
    f.assign(2, &[(&a, 1), (&b, 2), (&c, 2)]).await;
    let before = indexed(&f.node, &[pin_of(&a), pin_of(&b), pin_of(&c)]).await;
    assert_eq!(before.segment_count(), 3);
    assert_eq!(module_index_bytes(&f.node), ka + kb + kc);
    until(&f.node, || {
        f.node.module_index(tenant).unwrap().segment_count() == 1
    })
    .await;
    let merged = f.node.module_index(tenant).unwrap();
    for text in ["auth", "alpha lib", "app src"] {
        assert_eq!(ranking(&merged, text), ranking(&before, text), "{text}");
    }
    drop(before);
    assert_eq!(module_index_bytes(&f.node), ka + kb + kc);
    // A withdrawn build leaves the merged segment; a rewrite drops it, and the charges follow
    // the remaining shares once no index holds the replaced segment.
    f.assign(3, &[(&b, 2), (&c, 2)]).await;
    assert_eq!(merged.segment_count(), 1);
    drop(merged);
    until(&f.node, || {
        let index = f.node.module_index(tenant).unwrap();
        index.segment_count() == 1 && index.segment_builds(&index.segments()[0]) == 2
    })
    .await;
    assert_eq!(
        f.node.module_index(tenant).unwrap().builds(),
        [pin_of(&b), pin_of(&c)]
    );
    assert_eq!(module_index_bytes(&f.node), kb + kc);
    f.assign(4, &[]).await;
    assert_eq!(module_index_bytes(&f.node), 0);
    f.stop().await;
}

#[tokio::test]
async fn a_partition_0_withdrawn_during_the_first_loads_leaves_no_share() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut shards = vec![];
    for repository in [42u64, 43] {
        let section = module_section(
            repository,
            &format!("acme/repository-{repository}"),
            &["src"],
        );
        let build = repository.into();
        shards.push(module_shard(root.path(), &local, repository, build, &section, None).await);
    }
    let (a, b) = (&shards[0], &shards[1]);
    let (store, mut entered) = GateStorage::new(local.clone(), None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let tenant: TenantId = TENANT.parse().unwrap();
    assign(&node, placed(&node.identity, 1, &[(a, 1), (b, 1)]))
        .await
        .unwrap();
    // `a` installs while `b` still downloads.
    let mut first = None;
    for _ in 0..2 {
        let download = tokio::time::timeout(Duration::from_secs(10), entered.recv())
            .await
            .unwrap()
            .unwrap();
        first.get_or_insert(download);
    }
    let first = first.unwrap();
    let (installed, waiting) = if first.id() == a.id() { (a, b) } else { (b, a) };
    store.gate.add_permits(1);
    until(&node, || {
        let snapshot = node.search().registry().snapshot(tenant);
        snapshot.loaded_shard(installed.id()).is_some()
    })
    .await;
    assert!(node.module_index(tenant).is_none());
    // The installed one is withdrawn before the first loads end.
    assign(&node, placed(&node.identity, 2, &[(waiting, 1)]))
        .await
        .unwrap();
    store.gate.add_permits(1);
    ready(&node).await;
    assert_eq!(
        node.module_index(tenant).unwrap().builds(),
        [pin_of(waiting)]
    );
    assert_eq!(module_index_bytes(&node), share(waiting, root.path()));
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_refusal_for_capacity_that_ends_the_first_loads_publishes_the_module_index_at_once() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let text = varied_text(128 * 1024);
    let a = build_repository(root.path(), 1, 42, &[("a.txt", &text)], 512 * 1024);
    let b = build_repository(root.path(), 2, 43, &[("b.txt", &text)], 512 * 1024);
    upload(local.as_ref(), &a).await;
    upload(local.as_ref(), &b).await;
    let resident =
        |o: &corfedo_indexer::BuildOutput| shard_peak(o) - corfedo_shard::SHARD_LOAD_BYTES;
    // Either build fits alone, but not beside the other: the one that loads second waits for
    // memory while the first loads, and is refused for capacity once the first is installed.
    let mut config = node_config(root.path());
    managing(&mut config, shard_peak(&b) + resident(&a) / 2);
    // One load at a time, and passes only when woken: a later pass would publish only after a
    // minute.
    config.loads = 1;
    config.common.retry_ms = 60_000;
    config.compaction_ms = 60_000;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let shard = |o: &corfedo_indexer::BuildOutput| o.artifacts[0].0.clone();
    let (sa, sb) = (shard(&a), shard(&b));
    assign(&node, placed(&node.identity, 1, &[(&sa, 1), (&sb, 1)]))
        .await
        .unwrap();
    // The refusal ends the tenant's first loads, and the same pass publishes the module index
    // with the installed build.
    let mut changed = node.subscribe();
    let index = loop {
        if let Some(index) = node.module_index(TENANT.parse().unwrap()) {
            break index;
        }
        tokio::time::timeout(Duration::from_secs(30), changed.changed())
            .await
            .expect("module index watchdog")
            .unwrap();
    };
    let (installed, refused) = if index.builds() == [pin_of(&sa)] {
        (sa, sb)
    } else {
        (sb, sa)
    };
    assert_eq!(index.builds(), [pin_of(&installed)]);
    assert_eq!(
        placement_state(&node, &installed),
        (p::PlacementState::Ready, None)
    );
    assert_eq!(
        placement_state(&node, &refused).1.as_deref(),
        Some("load exceeds local memory capacity; waiting for loaded data to free memory")
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}
