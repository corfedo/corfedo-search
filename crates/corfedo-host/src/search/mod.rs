//! Platform-authorized artifact loading, durable fencing and internal engine services.
//!
//! [`Node`] owns the search node's state. The node state lock guards the accepted assignment, the
//! load tasks, the tenants' module indexes, the tenants' first loads and the cache bookkeeping,
//! and each change to them runs as one step under it: snapshot application (`assignment`), load
//! admission and the publication of finished loads (`scheduler`), the cache bookkeeping of
//! artifact commits and evictions (`load`), compaction commits (`compaction`), and readiness
//! sampling, which drops the record of the first loads once the node is loaded (`readiness`).
//! Cache commits and evictions do their disk work outside the lock. Requests read the serving
//! view, which only a holder of that lock replaces, so they never wait for it.
mod assignment;
mod authority;
pub mod cache;
mod capacity;
mod compaction;
mod first_loads;
mod load;
pub mod load_error;
mod memory;
mod modules;
mod readiness;
pub mod refusal;
mod scheduler;
use authority::{AUTHORITY_RECORD, Authority};
use load_error::LoadFailure;
use refusal::AssignmentRefusal;
pub mod control;
pub mod process;
pub mod server;
use anyhow::Result;
use corfedo_discovery::index::DiscoverySnapshot;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::{SearchConfig, durable, storage::Stores};
use corfedo_search::{PermitSource, SearchEngine, WorkerLimits, WorkerPool};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadState {
    Queued,
    Running,
    Retrying,
    Installed,
    Failed,
    Draining,
}

/// A shard load, keyed by its artifact.
#[derive(Clone)]
struct Task {
    key: ArtifactId,
    revision: u64,
    references: Vec<ArtifactReference>,
    cancel: WorkCancellation,
    /// Transfer bytes the running attempt reserves.
    transfer: u64,
    /// Cache bytes the running attempt's downloads add, reserved against `max_disk_bytes`.
    download: u64,
    attempts: u32,
    state: LoadState,
    failure: Option<LoadFailure>,
    retry_at: tokio::time::Instant,
}

impl Task {
    /// Whether readiness reports the task failed: it failed for good, or it waits in the queue
    /// for memory that the installed loads declare.
    fn failed(&self) -> bool {
        self.state == LoadState::Failed || self.failure == Some(LoadFailure::MemoryCapacity)
    }

    /// Whether the task has not ended: it is neither installed nor reported failed.
    fn pending(&self) -> bool {
        self.state != LoadState::Installed && !self.failed()
    }
}

/// What requests read: they take its lock only to clone the `Arc`, so they never wait on
/// reconciliation, publication or load bookkeeping. It is replaced under the node state lock.
#[derive(Clone)]
struct Serving {
    confirmed: bool,
    shutdown: bool,
    search: Arc<SearchEngine>,
    /// The module index of each tenant whose first loads have ended.
    modules: BTreeMap<TenantId, DiscoverySnapshot>,
}

struct State {
    authority: Authority,
    /// The accepted snapshot without node identity and resume cursor, its search placements
    /// sorted by artifact ID; empty before the first accepted snapshot.
    assigned: p::AssignmentSnapshot,
    /// The newest refused snapshot revision and why; cleared when a snapshot is accepted.
    refusal: Option<(u64, AssignmentRefusal)>,
    tasks: BTreeMap<ArtifactId, Task>,
    /// The module index of each tenant with search placements.
    modules: BTreeMap<TenantId, modules::Modules>,
    /// Each tenant's first loads.
    first_loads: first_loads::FirstLoads,
    cache: BTreeMap<ArtifactId, Arc<cache::CacheRecord>>,
    // Detached commit generations are unavailable to loads but remain disk-charged
    // until their metadata and data deletions are durable.
    retired_cache: BTreeMap<String, Arc<cache::CacheRecord>>,
    evictions: BTreeMap<ArtifactId, (u64, tokio::time::Instant)>,
    /// The placements (artifact ID, assignment revision) of the first snapshot accepted since the
    /// process start, while the node is not loaded; none before that snapshot.
    initial: Option<BTreeSet<([u8; 16], u64)>>,
}

/// Compute slots taken without waiting, each released when its permit drops.
fn permit_source(compute: &corfedo_runtime::Compute) -> PermitSource {
    let compute = compute.clone();
    Box::new(move || {
        compute
            .try_acquire_slot()
            .map(|permit| Box::new(permit) as Box<dyn Send>)
    })
}

impl State {
    fn cache_bytes(&self) -> u64 {
        self.cache
            .values()
            .chain(self.retired_cache.values())
            .map(|r| r.reference.size_bytes())
            .sum()
    }
}

pub struct Node {
    pub config: SearchConfig,
    pub identity: NodeIdentity,
    pub compute: corfedo_runtime::Compute,
    /// The ranking lane: the admission of the module ranking rounds, on their own
    /// [ranking slots](SearchConfig::ranking_slots) with as many waiting places as `compute`.
    /// A ranking call takes no compute slot and no search worker.
    pub ranking: corfedo_runtime::Compute,
    /// Extra search workers; each holds a `compute` slot while it scans.
    pub workers: WorkerPool,
    /// Published readiness: a current Control registration, valid certificates, and whether the node is loaded.
    pub readiness: Arc<corfedo_runtime::readiness::Readiness>,
    stores: Stores,
    cache: cache::Cache,
    state: Mutex<State>,
    serving: RwLock<Arc<Serving>>,
    notify: tokio::sync::Notify,
    /// Set when a load waits for memory; the compactor then rewrites segments that hold removed
    /// shards or builds.
    reclaim: Arc<AtomicBool>,
    compaction: tokio::sync::Notify,
    changes: tokio::sync::watch::Sender<u64>,
    running: AtomicUsize,
    reserved: AtomicU64,
    /// Managed memory: loads and the data they install.
    memory: MemoryBudget,
    /// The overlap pool: compactions' scratch and new segments, and replaced segments.
    overlap: MemoryBudget,
    _lock: durable::DirectoryLock,
    control_lane: Arc<tokio::sync::Semaphore>,
}

impl Node {
    /// Opens the node in its runtime directory: it takes the directory's process lock and publishes that it is
    /// not ready before it recovers anything.
    pub fn open(config: SearchConfig, stores: Stores) -> Result<Arc<Self>> {
        config.validate()?;
        let lock = durable::DirectoryLock::acquire(&config.common.data_dir)?;
        let readiness = Arc::new(corfedo_runtime::readiness::Readiness::open(
            &config.common.data_dir,
        ));
        Self::open_locked(config, stores, lock, readiness)
    }

    /// Opens the node of a validated `config` in the runtime directory whose process lock the caller took, with
    /// the readiness the caller publishes there.
    pub fn open_locked(
        config: SearchConfig,
        stores: Stores,
        lock: durable::DirectoryLock,
        readiness: Arc<corfedo_runtime::readiness::Readiness>,
    ) -> Result<Arc<Self>> {
        let path = config.common.data_dir.join(AUTHORITY_RECORD);
        let (authority, assigned) = if path.exists() {
            Authority::read(&path)?
        } else {
            Default::default()
        };
        let cache = cache::Cache::open(config.common.data_dir.join("cache"))?;
        let recovered = cache.recover(config.max_disk_bytes)?;
        let compute = corfedo_runtime::Compute::new(config.compute_slots, config.compute_queue)?;
        let ranking = corfedo_runtime::Compute::new(config.ranking_slots(), config.compute_queue)?;
        let mut limits = WorkerLimits::for_node(config.compute_slots);
        limits.query_threads = config.query_threads.unwrap_or(limits.query_threads);
        limits.tenant_workers = config.tenant_workers.unwrap_or(limits.tenant_workers);
        let workers = WorkerPool::new(limits, permit_source(&compute))?;
        Ok(Arc::new(Self {
            readiness,
            memory: MemoryBudget::new(config.managed_memory_bytes()),
            overlap: MemoryBudget::new(config.overlap_pool()),
            identity: config
                .common
                .node_identity(corfedo_runtime::identity::EngineRole::Search)?,
            compute,
            ranking,
            workers,
            config,
            stores,
            cache,
            state: Mutex::new(State {
                authority,
                assigned,
                refusal: None,
                tasks: BTreeMap::new(),
                modules: BTreeMap::new(),
                first_loads: Default::default(),
                cache: recovered
                    .into_iter()
                    .map(|(id, r)| (id, Arc::new(r)))
                    .collect(),
                retired_cache: BTreeMap::new(),
                evictions: BTreeMap::new(),
                initial: None,
            }),
            serving: RwLock::new(Arc::new(Serving {
                confirmed: false,
                shutdown: false,
                search: Arc::new(SearchEngine::new()),
                modules: BTreeMap::new(),
            })),
            notify: tokio::sync::Notify::new(),
            reclaim: Arc::new(AtomicBool::new(false)),
            compaction: tokio::sync::Notify::new(),
            changes: tokio::sync::watch::channel(0).0,
            running: AtomicUsize::new(0),
            reserved: AtomicU64::new(0),
            _lock: lock,
            control_lane: Arc::new(tokio::sync::Semaphore::new(1)),
        }))
    }

    /// The current serving view; held by a caller, it stays consistent while later views replace it.
    fn serving(&self) -> Arc<Serving> {
        self.serving.read().expect("serving view").clone()
    }

    /// Replaces the serving view; the caller holds the node state lock, which orders replacements.
    fn publish_serving(&self, _state: &State, update: impl FnOnce(&mut Serving)) {
        let mut next = Serving::clone(&self.serving());
        update(&mut next);
        let previous = std::mem::replace(
            &mut *self.serving.write().expect("serving view"),
            Arc::new(next),
        );
        // The replaced view's engines are released outside the view's lock.
        drop(previous);
    }

    pub fn ensure_serving(&self) -> Result<(), tonic::Status> {
        let s = self.serving();
        if s.confirmed && !s.shutdown {
            Ok(())
        } else {
            Err(tonic::Status::unavailable(
                "current assignments are not confirmed",
            ))
        }
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn changed(&self) {
        self.changes.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Stops compute admission and the ranking lane, waits for the requests running on either
    /// and then stops the search worker pool. Requests running during the drain keep their extra
    /// workers; new extra workers are refused once admission stops.
    pub async fn drain(self: &Arc<Self>) {
        tokio::join!(self.compute.join(), self.ranking.join());
        let node = self.clone();
        let _ = tokio::task::spawn_blocking(move || node.workers.shutdown()).await;
    }

    pub fn search(&self) -> Arc<SearchEngine> {
        self.serving().search.clone()
    }

    /// The tenant's module index in service, for a step to take when it starts; none until the
    /// tenant's first loads have ended.
    pub fn module_index(&self, tenant: TenantId) -> Option<DiscoverySnapshot> {
        self.serving().modules.get(&tenant).cloned()
    }

    /// The queued shard loads, the running loads, and the cache bytes.
    pub fn activity(&self) -> (usize, usize, u64) {
        let s = self.state.lock().expect("node state");
        (
            s.tasks
                .values()
                .filter(|t| t.state == LoadState::Queued || t.state == LoadState::Retrying)
                .count(),
            self.running.load(Ordering::Acquire),
            s.cache_bytes(),
        )
    }

    /// Managed admission charges, including data held by old snapshots and blocking work.
    /// Configured runtime/query headroom is separate from these managed charges.
    pub fn memory_usage(&self) -> MemoryUsage {
        self.memory.usage()
    }

    /// Overlap pool charges: compactions in progress and segments they replaced that old
    /// snapshots still hold.
    pub fn overlap_usage(&self) -> MemoryUsage {
        self.overlap.usage()
    }

    pub fn mapped_bytes(&self) -> u64 {
        self.memory.mapped_bytes()
    }

    /// The capacity the node registers; `prepare` refuses work only beyond it.
    pub(crate) fn capacity(&self) -> p::SearchCapacity {
        p::SearchCapacity {
            managed_memory_bytes: self.config.managed_memory_bytes(),
            max_disk_bytes: self.config.max_disk_bytes,
            max_concurrent_loads: self.config.loads as u32,
            max_assignments: self.config.max_assignments as u32,
            max_artifact_bytes: self.max_artifact_bytes(),
            min_output_revision: corfedo_indexer::MIN_READ_OUTPUT_REVISION,
        }
    }

    /// The storage backends the node reads artifacts from.
    pub(crate) fn storage_backends(&self) -> Vec<String> {
        self.stores.keys().cloned().collect()
    }

    fn max_artifact_bytes(&self) -> u64 {
        self.config
            .transfer_bytes
            .min(corfedo_storage::MAX_OBJECT_BYTES)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/search_memory_wait.rs"]
mod memory_wait_tests;
#[cfg(test)]
#[path = "../../../../tests/runtime/mod.rs"]
mod test_support;
