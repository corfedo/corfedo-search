//! A search node keeps one module index per tenant, built from the module records of one loaded
//! partition 0 per repository, and charges it within what the partition 0s declare.
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_discovery::index::MODULE_INDEX_BASE_BYTES;
use corfedo_host::search::Node;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, sync::Arc};
use support::*;
use tokio_util::sync::CancellationToken;

const MIB: u64 = 1024 * 1024;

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
        let records = module_records(repository, &format!("acme/repository-{repository}"), paths);
        records_shard(
            self.root.path(),
            &self.local,
            repository,
            build,
            &records,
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

/// What a partition 0 keeps charged for the module index: twice its module share.
fn kept(a: &ArtifactReference, root: &std::path::Path) -> u64 {
    let bytes = std::fs::read(root.join(format!("{}.shard", a.id()))).unwrap();
    a.resident_bytes() - corfedo_shard::shard_resident_bytes(&bytes).unwrap()
}

#[tokio::test]
async fn installs_and_withdrawals_rebuild_the_index_from_the_loaded_partition_0s() {
    let f = Fixture::start(|_| {}).await;
    let tenant: TenantId = TENANT.parse().unwrap();
    let a = f.shard(42, 1, &["src", "src/auth"]).await;
    let b = f.shard(43, 2, &["lib"]).await;
    assert!(f.node.module_index(tenant).is_none());
    f.assign(1, &[(&a, 1)]).await;
    ready(&f.node).await;
    // The search service reads the index in service.
    let index = indexed(&f.node, &[pin_of(&a)]).await;
    assert_eq!(index.snapshot().module_count(), 2);
    assert_eq!(
        index.snapshot().catalog(),
        BTreeMap::from([(RepositoryId::new(42).unwrap(), "acme/repository-42".into())])
    );
    drop(index);
    f.assign(2, &[(&a, 1), (&b, 2)]).await;
    let index = indexed(&f.node, &[pin_of(&a), pin_of(&b)]).await;
    assert_eq!(index.snapshot().module_count(), 3);
    drop(index);
    f.assign(3, &[(&b, 2)]).await;
    indexed(&f.node, &[pin_of(&b)]).await;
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
    ready(&f.node).await;
    f.stop().await;
}

#[tokio::test]
async fn undecodable_records_fail_their_partition_0_and_the_index_is_built_without_it() {
    let f = Fixture::start(|_| {}).await;
    let a = f.shard(42, 1, &["src"]).await;
    let decodes = f.shard(43, 2, &["lib"]).await;
    // Records of the greater assignment revision whose module names another repository, which
    // the records' checks refuse.
    let records = module_records(99, "acme/repository-43", &["lib"]);
    let undecodable = records_shard(f.root.path(), &f.local, 43, 3, &records, None).await;
    f.assign(1, &[(&a, 1), (&decodes, 1)]).await;
    indexed(&f.node, &[pin_of(&a), pin_of(&decodes)]).await;
    f.assign(2, &[(&a, 1), (&decodes, 1), (&undecodable, 2)])
        .await;
    until(&f.node, || {
        placement_state(&f.node, &undecodable).0 == p::PlacementState::Failed
    })
    .await;
    assert_eq!(
        placement_state(&f.node, &undecodable),
        (
            p::PlacementState::Failed,
            Some("invalid artifact; permanent".into())
        )
    );
    // The repository keeps the build whose records decode.
    let index = indexed(&f.node, &[pin_of(&a), pin_of(&decodes)]).await;
    assert_eq!(index.snapshot().module_count(), 2);
    for shard in [&a, &decodes] {
        assert_eq!(
            placement_state(&f.node, shard),
            (p::PlacementState::Ready, None)
        );
    }
    // Without another build the repository has no modules.
    f.assign(3, &[(&a, 1), (&undecodable, 2)]).await;
    indexed(&f.node, &[pin_of(&a)]).await;
    f.stop().await;
}

#[tokio::test]
async fn a_refused_first_rebuild_fails_the_partition_0s_until_a_rebuild_succeeds() {
    let mut managed = 0;
    let f = Fixture::start(|config| {
        config.max_memory_bytes = 1024 * 1024 * 1024;
        managed = 192 * MIB;
        managing(config, managed);
    })
    .await;
    let a = f.shard(42, 1, &["src"]).await;
    // A shard of repository 43 that keeps so much charged for the module index that the rebuild
    // envelope does not fit beside it.
    let records = module_records(43, "acme/large", &["lib"]);
    let large = records_shard(f.root.path(), &f.local, 43, 2, &records, Some(managed / 2)).await;
    f.assign(1, &[(&a, 1), (&large, 1)]).await;
    let refused = (
        p::PlacementState::Failed,
        Some("load exceeds local memory capacity; waiting for loaded data to free memory".into()),
    );
    until(&f.node, || {
        placement_state(&f.node, &a) == refused && placement_state(&f.node, &large) == refused
    })
    .await;
    assert!(f.node.module_index(TENANT.parse().unwrap()).is_none());
    // Withdrawing the large shard leaves room for the rebuild.
    f.assign(2, &[(&a, 1)]).await;
    ready(&f.node).await;
    indexed(&f.node, &[pin_of(&a)]).await;
    f.stop().await;
}

#[tokio::test]
async fn a_partition_0_that_declares_less_than_twice_its_module_share_fails_alone() {
    let f = Fixture::start(|_| {}).await;
    let a = f.shard(42, 1, &["src"]).await;
    let declared = f.shard(43, 2, &["lib"]).await;
    // A build of the greater assignment revision whose records exceed the share it declares,
    // which only a rebuild that decodes them finds.
    let records = module_records(43, "acme/repository-43", &["lib", "src"]);
    let share = corfedo_discovery::index::module_records_resident_bytes(&records).unwrap();
    let undeclared = records_shard(
        f.root.path(),
        &f.local,
        43,
        3,
        &records,
        Some(2 * (share - 1)),
    )
    .await;
    f.assign(1, &[(&a, 1), (&declared, 1)]).await;
    indexed(&f.node, &[pin_of(&a), pin_of(&declared)]).await;
    f.assign(2, &[(&a, 1), (&declared, 1), (&undeclared, 2)])
        .await;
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
    // The repository keeps the build within its share; the rest of the tenant is indexed.
    indexed(&f.node, &[pin_of(&a), pin_of(&declared)]).await;
    for shard in [&a, &declared] {
        assert_eq!(
            placement_state(&f.node, shard),
            (p::PlacementState::Ready, None)
        );
    }
    f.assign(3, &[(&a, 1), (&undeclared, 2)]).await;
    indexed(&f.node, &[pin_of(&a)]).await;
    f.stop().await;
}

#[tokio::test]
async fn a_rebuild_runs_beside_a_load_that_waits_for_the_share_it_releases() {
    // The rebuild after the withdrawal holds no builds; the later build's partition 1 has a load
    // charge above its envelope, so that load is tried first.
    let rebuild = corfedo_discovery::index::module_index_envelope(std::iter::empty());
    let f = Fixture::start(|config| {
        config.max_memory_bytes = 1024 * 1024 * 1024;
        managing(config, rebuild + 55 * MIB);
    })
    .await;
    let records = |repository| module_records(repository, "acme/repository", &["src"]);
    let a = records_shard(f.root.path(), &f.local, 42, 1, &records(42), Some(20 * MIB)).await;
    let parts = |ordinal| Partition::new(ordinal, 2).unwrap();
    let b = partition_shard(f.root.path(), &f.local, 43, 2, parts(0), &records(43), None).await;
    let b1 = partition_shard(
        f.root.path(),
        &f.local,
        43,
        2,
        parts(1),
        &[],
        Some(rebuild + 35 * MIB),
    )
    .await;
    f.assign(1, &[(&a, 1)]).await;
    indexed(&f.node, &[pin_of(&a)]).await;
    // The index in service pins the withdrawn shard's module share, which the load of b's
    // partition 1 needs; a rebuild fits beside it and releases it.
    f.assign(2, &[(&b, 2), (&b1, 2)]).await;
    indexed(&f.node, &[pin_of(&b)]).await;
    ready(&f.node).await;
    assert_eq!(
        module_index_bytes(&f.node),
        kept(&b, f.root.path()) + MODULE_INDEX_BASE_BYTES
    );
    f.stop().await;
}

#[tokio::test]
async fn while_a_rebuild_is_refused_the_partition_0s_outside_the_index_fail() {
    let f = Fixture::start(|config| {
        config.max_memory_bytes = 1024 * 1024 * 1024;
        managing(config, 280 * MIB);
    })
    .await;
    let records = |repository| module_records(repository, "acme/repository", &["src"]);
    // Two builds of repository 42: the older keeps much charged and is not chosen.
    let older = records_shard(f.root.path(), &f.local, 42, 1, &records(42), Some(60 * MIB)).await;
    let chosen = f.shard(42, 2, &["src"]).await;
    f.assign(1, &[(&older, 1), (&chosen, 1)]).await;
    ready(&f.node).await;
    indexed(&f.node, &[pin_of(&chosen)]).await;
    // A later placement that keeps as much leaves no room for the rebuild that would take it.
    let later = records_shard(f.root.path(), &f.local, 44, 3, &records(44), Some(60 * MIB)).await;
    f.assign(2, &[(&older, 1), (&chosen, 1), (&later, 2)]).await;
    let refused = (
        p::PlacementState::Failed,
        Some("load exceeds local memory capacity; waiting for loaded data to free memory".into()),
    );
    until(&f.node, || placement_state(&f.node, &later) == refused).await;
    assert_eq!(placement_state(&f.node, &older), refused);
    assert_eq!(
        placement_state(&f.node, &chosen),
        (p::PlacementState::Ready, None)
    );
    // Withdrawing the older build frees its charge; the rebuild runs and the placement is ready.
    f.assign(3, &[(&chosen, 1), (&later, 2)]).await;
    indexed(&f.node, &[pin_of(&chosen), pin_of(&later)]).await;
    ready(&f.node).await;
    f.stop().await;
}

#[tokio::test]
async fn module_shares_stay_charged_until_no_index_holds_their_build() {
    let f = Fixture::start(|_| {}).await;
    let tenant: TenantId = TENANT.parse().unwrap();
    let root = f.root.path().to_owned();
    let a = f.shard(42, 1, &["src", "src/auth", "tests"]).await;
    let b = f.shard(43, 2, &["lib"]).await;
    let (ka, kb) = (kept(&a, &root), kept(&b, &root));
    assert!(ka > 0 && kb > 0);
    // The managed charges never fall below what the indexes alive retain.
    let covered = |indexes: &[&Arc<corfedo_host::search::ModuleIndex>]| {
        let retained: u64 = indexes
            .iter()
            .map(|i| i.snapshot().memory_charge_bytes())
            .sum();
        assert!(module_index_bytes(&f.node) >= retained);
    };
    // A loaded partition 0 keeps twice its module share beside its reader and segment; the
    // index in service keeps the base slack.
    f.assign(1, &[(&a, 1)]).await;
    let first = indexed(&f.node, &[pin_of(&a)]).await;
    assert_eq!(module_index_bytes(&f.node), ka + MODULE_INDEX_BASE_BYTES);
    covered(&[&first]);
    // Its superindex share, what a merge may take for its keys, leaves the module share out.
    let snapshot = f.node.search().registry().snapshot(tenant);
    let shard = snapshot.loaded_shard(a.id()).unwrap();
    assert_eq!(
        snapshot.superindex().merge_bytes(),
        a.resident_bytes() - ka - shard.reader.memory_charge_bytes().unwrap()
    );
    let usage = f.node.memory_usage();
    assert_eq!(
        usage.used,
        usage.classes[MemoryClass::Reader as usize]
            + usage.classes[MemoryClass::Superindex as usize]
            + ka
            + MODULE_INDEX_BASE_BYTES
    );
    // A request holds the index while an install replaces it; both keep their base slack.
    f.assign(2, &[(&a, 1), (&b, 2)]).await;
    let second = indexed(&f.node, &[pin_of(&a), pin_of(&b)]).await;
    assert_eq!(
        module_index_bytes(&f.node),
        ka + kb + 2 * MODULE_INDEX_BASE_BYTES
    );
    covered(&[&first, &second]);
    // While the replaced index is held no rebuild starts, and the withdrawn build's share stays
    // charged with the indexes that hold it.
    f.assign(3, &[(&b, 2)]).await;
    ready(&f.node).await;
    tokio::time::sleep(std::time::Duration::from_millis(
        10 * u64::from(f.node.config.common.retry_ms),
    ))
    .await;
    assert!(Arc::ptr_eq(&f.node.module_index(tenant).unwrap(), &second));
    assert_eq!(
        module_index_bytes(&f.node),
        ka + kb + 2 * MODULE_INDEX_BASE_BYTES
    );
    covered(&[&first, &second]);
    // Once it is dropped the rebuild runs; the index it replaces still holds the share.
    drop(first);
    let third = indexed(&f.node, &[pin_of(&b)]).await;
    assert_eq!(
        module_index_bytes(&f.node),
        ka + kb + 2 * MODULE_INDEX_BASE_BYTES
    );
    covered(&[&second, &third]);
    // The share is released with the last index that holds its build.
    drop(second);
    assert_eq!(module_index_bytes(&f.node), kb + MODULE_INDEX_BASE_BYTES);
    drop(third);
    f.assign(4, &[]).await;
    assert_eq!(module_index_bytes(&f.node), 0);
    f.stop().await;
}
