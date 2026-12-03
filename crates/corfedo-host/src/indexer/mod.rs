//! Capacity-enforced build attempts, authoritative lease renewal and durable terminal reporting.
//!
//! `Indexer` holds the state its submodules share: the process phase and the active attempts. `lifecycle` registers
//! with Control and claims builds, `assignment` validates each claim, and `attempt` runs it, fetching through `git`,
//! while `lease` renews its authority. The attempt persists its completion in the `outbox`, and `reporting` delivers it.
//! `purge` applies the platform's purge feed to the repository `cache`. `process` composes the indexer process.
mod assignment;
mod attempt;
pub mod cache;
pub mod git;
mod lease;
mod lifecycle;
pub mod outbox;
pub mod process;
mod purge;
mod reporting;
use anyhow::Result;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::{
    Clock, IndexerConfig, Platform, ProcessState, durable, interval, storage::Stores,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::AtomicU32},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

struct Active {
    progress: Arc<Mutex<p::BuildProgress>>,
    cancel: CancellationToken,
    report_ack: Option<tokio::sync::oneshot::Sender<p::CompletionDecision>>,
}

struct State {
    phase: ProcessState,
    drain_requested: bool,
    active: BTreeMap<BuildAttemptIdentity, Active>,
    /// Reports retired with the platform's decision, counted when the outbox retires them.
    completed: u64,
    failed: u64,
    handed_over: u64,
    refused: u64,
}

pub struct Indexer {
    pub config: IndexerConfig,
    pub identity: NodeIdentity,
    platform: Platform,
    stores: Stores,
    clock: Clock,
    state: Mutex<State>,
    outbox: Arc<outbox::Outbox>,
    memory: MemoryBudget,
    reporting: reporting::Reporting,
    cache: Option<Arc<cache::RepositoryCache>>,
    /// Heartbeat interval acknowledged by Control; the purge feed is polled on it.
    heartbeat_ms: AtomicU32,
    /// Published readiness: a current Control registration and valid certificates.
    pub readiness: Arc<corfedo_runtime::readiness::Readiness>,
    _lock: durable::DirectoryLock,
}

impl Indexer {
    /// Opens the indexer in its runtime directory: it takes the directory's process lock and publishes that it
    /// is not ready before it recovers anything.
    pub fn open(config: IndexerConfig, platform: Platform, stores: Stores) -> Result<Arc<Self>> {
        config.validate()?;
        let lock = durable::DirectoryLock::acquire(&config.common.data_dir)?;
        let readiness = Arc::new(corfedo_runtime::readiness::Readiness::open(
            &config.common.data_dir,
        ));
        Self::open_locked(config, platform, stores, lock, readiness)
    }

    /// Opens the indexer of a validated `config` in the runtime directory whose process lock the caller took,
    /// with the readiness the caller publishes there.
    pub fn open_locked(
        config: IndexerConfig,
        platform: Platform,
        stores: Stores,
        lock: durable::DirectoryLock,
        readiness: Arc<corfedo_runtime::readiness::Readiness>,
    ) -> Result<Arc<Self>> {
        let work = config.common.data_dir.join("work");
        std::fs::create_dir_all(&work)?;
        // No consumers survive the exclusive process lock after restart.
        for entry in std::fs::read_dir(&work)? {
            let p = entry?.path();
            if p.is_dir() {
                std::fs::remove_dir_all(p)?;
            } else {
                std::fs::remove_file(p)?;
            }
        }
        let outbox = Arc::new(outbox::Outbox::open(
            config.common.data_dir.join("outbox"),
            config.max_pending_results,
        )?);
        outbox.cleanup_staging()?;
        outbox.recover()?;
        let cache = match &config.repository_cache {
            Some(limits) => {
                let cache = cache::RepositoryCache::open(
                    config.common.data_dir.join("repos"),
                    limits.clone(),
                )?;
                cache.evict()?;
                tracing::info!(name: "corfedo_repository_cache_opened", cache_id = %cache.id(), bytes = cache.bytes(), "repository cache opened");
                Some(Arc::new(cache))
            }
            None => None,
        };
        Ok(Arc::new(Self {
            cache,
            heartbeat_ms: AtomicU32::new(config.common.heartbeat_ms),
            readiness,
            memory: MemoryBudget::new(config.max_build_memory_bytes),
            reporting: Default::default(),
            identity: config
                .common
                .node_identity(corfedo_runtime::identity::EngineRole::Indexer)?,
            config,
            platform,
            stores,
            clock: Clock::default(),
            state: Mutex::new(State {
                phase: ProcessState::Reregistering,
                drain_requested: false,
                active: BTreeMap::new(),
                completed: 0,
                failed: 0,
                handed_over: 0,
                refused: 0,
            }),
            outbox,
            _lock: lock,
        }))
    }

    pub fn activity(&self) -> p::IndexerActivity {
        let s = self.state.lock().expect("indexer state");
        let memory = self.memory.usage();
        tracing::info!(
            corfedo_build_memory_bytes = memory.used,
            corfedo_build_memory_peak = memory.peak,
            corfedo_build_memory_waiting = memory.waiting,
            "indexer build admission"
        );
        tracing::info!(
            corfedo_handed_over_reports = s.handed_over,
            corfedo_occupied_slots = s.active.len(),
            corfedo_completed_builds = s.completed,
            corfedo_failed_builds = s.failed,
            corfedo_refused_reports = s.refused,
            phase = ?s.phase,
            "indexer activity"
        );
        p::IndexerActivity {
            occupied_slots: s.active.len() as u32,
            active_builds: s
                .active
                .iter()
                .map(|(build, a)| p::ActiveBuild {
                    build: Some(build.into()),
                    phase: a.progress.lock().expect("progress").phase,
                })
                .collect(),
        }
    }

    /// The reports this process retired as completed and failed builds, as the activity log
    /// reports them.
    pub fn finished_builds(&self) -> (u64, u64) {
        let s = self.state.lock().expect("indexer state");
        (s.completed, s.failed)
    }

    pub fn memory_usage(&self) -> MemoryUsage {
        self.memory.usage()
    }

    pub fn phase(&self) -> ProcessState {
        self.state.lock().expect("indexer state").phase
    }

    async fn pending(&self) -> Result<BTreeMap<String, p::CompleteBuildRequest>> {
        let outbox = self.outbox.clone();
        tokio::task::spawn_blocking(move || outbox.recover()).await?
    }
}
