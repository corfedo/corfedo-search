//! The load scheduler: it admits queued loads and module index rebuilds within the node's load,
//! transfer, disk and memory limits, applies finished attempts to their tasks and publishes
//! installed shards, and runs the compactor beside them.
use super::load::{Data, Prepared};
use super::load_error::LoadFailure;
use super::modules::{self, Excluded};
use super::{Key, LoadState, Node, Serving, State, Task, memory};
use anyhow::Result;
use corfedo_model::*;
use corfedo_search::registry::{InstallToken, PreparedShard};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

impl Node {
    /// What the installed loads declare: the resident bytes of loaded shards and the base slack
    /// of each module index in service. Memory the node holds beyond it is transient or
    /// reclaimable.
    fn declared_bytes(tasks: &BTreeMap<Key, Task>, serving: &Serving) -> u64 {
        tasks
            .values()
            .filter(|t| t.state == LoadState::Installed)
            .map(memory::resident)
            .sum::<u64>()
            + corfedo_discovery::index::MODULE_INDEX_BASE_BYTES * serving.modules.len() as u64
    }

    fn log_capacity(&self, s: &Shortfall) {
        let usage = self.memory.usage();
        tracing::error!(
            name: "corfedo_load_memory_capacity",
            node = self.identity.id.as_str(),
            incarnation = %self.identity.incarnation,
            tenant = %s.tenant,
            artifact = s.artifact.map(display),
            repository = s.repository,
            code = LoadFailure::MemoryCapacity.code(),
            required = s.required,
            declared = s.declared,
            available = self.config.managed_memory_bytes().saturating_sub(s.declared),
            managed = self.config.managed_memory_bytes(),
            charged = usage.used,
            max_memory_bytes = self.config.max_memory_bytes,
            memory_headroom_bytes = self.config.memory_headroom(),
            overlap_pool_bytes = self.config.overlap_pool(),
            reserved_bytes = self.reserved.load(Ordering::Acquire),
            "load exceeds the node's memory capacity"
        );
    }

    pub async fn run_scheduler(self: Arc<Self>, stop: CancellationToken) -> Result<()> {
        let mut running = tokio::task::JoinSet::new();
        let mut reserved = 0u64;
        // Cache bytes the running loads' downloads add; committed downloads count again in the
        // cache until their load finishes.
        let mut downloading = 0u64;
        // Running loads that download.
        let mut running_downloads = 0usize;
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let mut tick =
            tokio::time::interval(Duration::from_millis(self.config.common.retry_ms.into()));
        let background_stop = stop.child_token();
        let compactor = tokio::spawn(self.clone().run_compactor(background_stop.clone()));
        let capacity_log = tokio::spawn(self.clone().run_capacity_log(background_stop.clone()));
        let outcome: Result<()> = async {
            loop {
                if stop.is_cancelled() {
                    break;
                }
                let this = self.clone();
                let (occupied, occupied_downloads) = (running.len(), running_downloads);
                let (selected, rejected) = tokio::task::spawn_blocking(move || {
                    let mut selected = Vec::new();
                    let mut rejected = Vec::new();
                    let mut reservation = reserved;
                    let mut disk_reservation = downloading;
                    let mut s = this.state.lock().expect("node state");
                    let serving = this.serving();
                    let State {
                        tasks, first_loads, ..
                    } = &mut *s;
                    if first_loads.prune(tasks) {
                        // A tenant whose first loads ended is compacted at once.
                        this.compaction.notify_one();
                    }
                    modules::prepare_rebuilds(&mut s, &serving);
                    let disk = s.cache_bytes();
                    let cached: BTreeSet<_> = s.cache.keys().copied().collect();
                    let declared = Self::declared_bytes(&s.tasks, &serving);
                    let managed = this.config.managed_memory_bytes();
                    // A module index rebuild is a candidate only in a pass that gave it inputs.
                    let mut candidates: Vec<_> = s
                        .tasks
                        .values_mut()
                        .filter(|task| {
                            matches!(task.state, LoadState::Queued | LoadState::Retrying)
                                && task.retry_at <= tokio::time::Instant::now()
                                && (!matches!(task.key, Key::Modules(_)) || task.modules.is_some())
                        })
                        .collect();
                    // Large transient peaks must run before smaller loads consume retained
                    // headroom.
                    candidates.sort_by_key(|task| std::cmp::Reverse(memory::peak(task)));
                    // Once a load waits, smaller loads behind it wait too. A rebuild of a tenant
                    // with an index in service is still tried: it holds no transfer or disk, it
                    // releases the module shares of withdrawn partition 0s that a waiting load may
                    // need, and its base slack replaces one already declared. A first rebuild waits
                    // like a load.
                    let mut waiting = false;
                    // A load that downloads takes one of the node's load slots; a load from the
                    // cache and a rebuild run beside them, up to one per core.
                    let (mut downloads, mut local) =
                        (occupied_downloads, occupied - occupied_downloads);
                    for task in candidates {
                        if downloads >= this.config.loads && local >= cores {
                            break;
                        }
                        let (transfer, download) = transfer(task, &cached);
                        if if download > 0 {
                            downloads >= this.config.loads
                        } else {
                            local >= cores
                        } {
                            continue;
                        }
                        if waiting
                            && !matches!(
                                task.key,
                                Key::Modules(tenant) if serving.modules.contains_key(&tenant)
                            )
                        {
                            continue;
                        }
                        if matches!(task.state, LoadState::Queued | LoadState::Retrying)
                            && task.retry_at <= tokio::time::Instant::now()
                            && reservation + transfer <= this.config.transfer_bytes
                            && (download == 0
                                || disk
                                    .saturating_add(disk_reservation)
                                    .saturating_add(download)
                                    <= this.config.max_disk_bytes)
                        {
                            let peak = memory::peak(task);
                            let memory = match this.memory.reserve_within(
                                peak,
                                MemoryClass::Loading,
                                managed,
                            ) {
                                Ok(charge) => charge,
                                // A load that what the installed loads declare leaves no room for
                                // stays queued and is reported failed; each pass checks it again,
                                // so it loads once removals free that room. Any other shortfall is
                                // memory that transient owners or removed shards hold: the load
                                // waits, and the compactor reclaims removed shards' segments.
                                Err(_) => {
                                    let failure = if declared.saturating_add(peak) > managed {
                                        LoadFailure::MemoryCapacity
                                    } else {
                                        this.reclaim.store(true, Ordering::Release);
                                        this.compaction.notify_one();
                                        LoadFailure::MemoryBusy
                                    };
                                    if task.failure != Some(failure) {
                                        task.failure = Some(failure);
                                        this.changed();
                                        rejected
                                            .push((Shortfall::new(task, peak, declared), failure));
                                    }
                                    waiting |= failure == LoadFailure::MemoryBusy;
                                    continue;
                                }
                            };
                            task.state = LoadState::Running;
                            task.failure = None;
                            task.attempts += 1;
                            task.transfer = transfer;
                            task.download = download;
                            reservation += transfer;
                            disk_reservation += download;
                            if download > 0 {
                                downloads += 1;
                            } else {
                                local += 1;
                            }
                            selected.push((task.clone(), memory));
                        } else {
                            // Keep headroom for the next largest operation while transfers/disk
                            // drain.
                            waiting = true;
                        }
                    }
                    // A rebuild refused for memory capacity is reported until a rebuild succeeds.
                    let State { tasks, modules, .. } = &mut *s;
                    for (tenant, m) in modules.iter_mut() {
                        if let Some(failure @ LoadFailure::MemoryCapacity) =
                            tasks.get(&Key::Modules(*tenant)).and_then(|t| t.failure)
                        {
                            m.refused = true;
                            if !serving.modules.contains_key(tenant) {
                                m.first_failure = Some(failure);
                            }
                        }
                    }
                    (selected, rejected)
                })
                .await?;
                for (shortfall, failure) in rejected {
                    if failure == LoadFailure::MemoryBusy {
                        tracing::debug!(
                            tenant = %shortfall.tenant,
                            artifact = shortfall.artifact.map(display),
                            required = shortfall.required,
                            "load waits for memory held by other owners"
                        );
                        continue;
                    }
                    self.log_capacity(&shortfall);
                }
                for (task, memory) in selected {
                    reserved += task.transfer;
                    downloading += task.download;
                    running_downloads += usize::from(task.download > 0);
                    self.running.fetch_add(1, Ordering::AcqRel);
                    self.reserved.fetch_add(task.transfer, Ordering::AcqRel);
                    let this = self.clone();
                    running.spawn(async move {
                        let result = this.load(&task, Arc::new(memory)).await;
                        (task, result)
                    });
                }
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = self.notify.notified() => {}
                    _ = tick.tick() => {
                        let this = self.clone();
                        tokio::task::spawn_blocking(move || this.evict()).await??;
                    }
                    result = running.join_next(), if !running.is_empty() => {
                        // Loads that finished meanwhile are published with this one.
                        let mut finished = vec![result.expect("load task")?];
                        while let Some(result) = running.try_join_next() {
                            finished.push(result?);
                        }
                        for (task, _) in &finished {
                            reserved -= task.transfer;
                            downloading -= task.download;
                            running_downloads -= usize::from(task.download > 0);
                            self.running.fetch_sub(1, Ordering::AcqRel);
                            self.reserved.fetch_sub(task.transfer, Ordering::AcqRel);
                        }
                        let this = self.clone();
                        tokio::task::spawn_blocking(move || this.finish(finished)).await??;
                    }
                }
            }
            Ok(())
        }
        .await;
        background_stop.cancel();
        let _ = compactor.await;
        let _ = capacity_log.await;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut s = this.state.lock().expect("node state");
            this.publish_serving(&s, |v| v.shutdown = true);
            for t in s.tasks.values_mut() {
                t.cancel.cancel();
                t.state = LoadState::Draining;
            }
        })
        .await?;
        let mut outcome = outcome;
        while let Some(result) = running.join_next().await {
            match result {
                Ok((task, result)) => {
                    self.running.fetch_sub(1, Ordering::AcqRel);
                    self.reserved.fetch_sub(task.transfer, Ordering::AcqRel);
                    let this = self.clone();
                    let completed =
                        tokio::task::spawn_blocking(move || this.finish(vec![(task, result)]))
                            .await;
                    match completed {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            if outcome.is_ok() {
                                outcome = Err(e);
                            }
                        }
                        Err(e) => {
                            if outcome.is_ok() {
                                outcome = Err(e.into());
                            }
                        }
                    }
                }
                Err(e) => {
                    if outcome.is_ok() {
                        outcome = Err(e.into());
                    }
                }
            }
        }
        outcome
    }

    /// Applies finished loads under one node state lock. Shards are published with one
    /// registry snapshot per tenant, so loads that finish together copy the snapshot once.
    fn finish(&self, finished: Vec<(Task, Result<Prepared>)>) -> Result<()> {
        let mut events = vec![];
        let mut s = self.state.lock().expect("node state");
        let serving = self.serving();

        // Prepared shards are collected per tenant and published after the loop, one batch per
        // tenant.
        type Installing = (
            Key,
            InstallToken,
            PreparedShard,
            Option<Arc<modules::ModuleShare>>,
        );
        let mut shards: BTreeMap<TenantId, Vec<Installing>> = BTreeMap::new();

        for (task, result) in finished {
            // A result counts only for the current attempt of a task still assigned, and not after
            // shutdown.
            let current = s
                .tasks
                .get(&task.key)
                .is_some_and(|t| t.revision == task.revision && t.attempts == task.attempts)
                && !task.cancel.is_cancelled()
                && !serving.shutdown;
            if !current {
                continue;
            }

            match result {
                Ok(p) => match p.data {
                    Data::Shard(prepared, share) => {
                        let a = &task.references[0];
                        let tenant = a.content().tenant_id;
                        let snapshot = serving.search.registry().snapshot(tenant);
                        let token = InstallToken {
                            tenant,
                            snapshot_revision: snapshot.revision().expect("confirmed snapshot"),
                            artifact: a.clone(),
                            assignment_revision: snapshot.desired()[&a.id()].assignment_revision,
                        };
                        shards
                            .entry(tenant)
                            .or_default()
                            .push((task.key, token, *prepared, share));
                    }
                    Data::Modules(rebuilt) => {
                        let Key::Modules(tenant) = task.key else {
                            anyhow::bail!("module index task")
                        };
                        let builds = rebuilt.index.snapshot().builds().len();
                        let excluded = self.install_modules(&mut s, &task, tenant, *rebuilt);
                        let target = LoadTarget::new(&serving, &task);
                        if task.attempts > 1 {
                            events.push(LoadEvent::Recovered {
                                target: LoadTarget::new(&serving, &task),
                                attempt: task.attempts,
                            });
                        }
                        events.push(LoadEvent::ModulesInstalled {
                            target,
                            builds,
                            attempt: task.attempts,
                            excluded,
                        });
                    }
                },
                Err(error) => {
                    let target = LoadTarget::new(&serving, &task);
                    let state = &mut *s;
                    let t = state.tasks.get_mut(&task.key).expect("task");
                    let failure = LoadFailure::classify(&error);
                    t.failure = Some(failure);
                    // Memory held by other owners: the load waits in the queue without using an
                    // attempt.
                    if failure == LoadFailure::MemoryBusy {
                        t.attempts -= 1;
                        t.state = LoadState::Queued;
                        t.retry_at = tokio::time::Instant::now()
                            + Duration::from_millis(self.config.common.retry_ms.into());
                        tracing::debug!(name: "corfedo_load_memory_wait", tenant = %target.tenant,
                            error = %format!("{error:#}"),
                            "load waits for memory held by other owners");
                        continue;
                    }

                    // Any other failure is retried after a delay that grows with each attempt, for
                    // at most three attempts; a failure that cannot be retried fails the task at
                    // once.
                    t.state = if !failure.retryable() || t.attempts >= 3 {
                        LoadState::Failed
                    } else {
                        LoadState::Retrying
                    };
                    t.retry_at = tokio::time::Instant::now()
                        + Duration::from_millis(
                            u64::from(self.config.common.retry_ms) * u64::from(t.attempts),
                        );

                    if let Key::Modules(tenant) = task.key {
                        t.modules = None;
                        let m = state.modules.get_mut(&tenant).expect("module index state");
                        if !serving.modules.contains_key(&tenant) {
                            m.first_failure = Some(failure);
                        }
                        // A partition 0 installed or withdrawn during a failed rebuild is new work.
                        if std::mem::take(&mut m.stale) && t.state == LoadState::Failed {
                            t.state = LoadState::Queued;
                            t.attempts = 0;
                            t.failure = None;
                        }
                    }

                    events.push(LoadEvent::Failed {
                        target,
                        attempt: t.attempts,
                        failure,
                        retry: (t.state == LoadState::Retrying).then(|| {
                            u64::from(self.config.common.retry_ms) * u64::from(t.attempts)
                        }),
                        error: format!("{error:#}"),
                    });
                }
            }
        }

        for (tenant, batch) in shards {
            let (keys, batch): (Vec<_>, Vec<_>) = batch
                .into_iter()
                .map(|(key, token, prepared, share)| {
                    let revision = token.assignment_revision;
                    ((key, revision, share), (token, prepared))
                })
                .unzip();
            // Publication reserves no memory: the batch's readers, segments and module shares are
            // charged at preparation, and ordinal tables are outside the managed budget.
            let results = serving.search.registry().install_batch(tenant, batch);
            for ((key, revision, share), result) in keys.into_iter().zip(results) {
                if let (Ok(_), Key::Shard(id), Some(share)) = (&result, &key, share) {
                    modules::installed(&mut s, tenant, *id, revision, share);
                }
                let target = LoadTarget::new(&serving, &s.tasks[&key]);
                let t = s.tasks.get_mut(&key).expect("task");
                match result {
                    Ok(_) => {
                        t.state = LoadState::Installed;
                        t.failure = None;
                        if t.attempts > 1 {
                            events.push(LoadEvent::Recovered {
                                target,
                                attempt: t.attempts,
                            });
                        }
                    }
                    Err(error) => {
                        t.state = LoadState::Failed;
                        t.failure = Some(LoadFailure::Publication);
                        events.push(LoadEvent::Failed {
                            target,
                            attempt: t.attempts,
                            failure: LoadFailure::Publication,
                            retry: None,
                            error: format!("{error:#}"),
                        });
                    }
                }
            }
        }

        // Events are emitted outside the state lock.
        drop(s);
        // The view this publication started from holds the replaced module indexes.
        drop(serving);
        for event in events {
            event.emit(&self.identity);
        }
        self.notify.notify_one();
        self.changed();
        Ok(())
    }
}

/// What a load event refers to, captured under the node state lock.
struct LoadTarget {
    kind: &'static str,
    tenant: TenantId,
    artifact: Option<ArtifactId>,
    repository: Option<u64>,
    assignment_revision: Option<u64>,
}

impl LoadTarget {
    fn new(serving: &Serving, task: &Task) -> Self {
        match &task.key {
            Key::Shard(id) => {
                let content = task.references[0].content();
                Self {
                    kind: "shard",
                    tenant: content.tenant_id,
                    artifact: Some(*id),
                    repository: Some(content.repository_id.get()),
                    assignment_revision: serving
                        .search
                        .registry()
                        .snapshot(content.tenant_id)
                        .desired()
                        .get(id)
                        .map(|d| d.assignment_revision.get()),
                }
            }
            Key::Modules(tenant) => Self {
                kind: "modules",
                tenant: *tenant,
                artifact: None,
                repository: None,
                assignment_revision: None,
            },
        }
    }
}

/// A load outcome, logged after the node state lock is released.
enum LoadEvent {
    Failed {
        target: LoadTarget,
        attempt: u32,
        failure: LoadFailure,
        /// Delay before the next attempt; `None` when the failure is terminal.
        retry: Option<u64>,
        error: String,
    },
    Recovered {
        target: LoadTarget,
        attempt: u32,
    },
    /// A module index put in service, of `builds` builds, without the partition 0s whose
    /// records do not decode or exceed their declared share.
    ModulesInstalled {
        target: LoadTarget,
        builds: usize,
        attempt: u32,
        excluded: Vec<Excluded>,
    },
}

impl LoadEvent {
    fn emit(self, node: &NodeIdentity) {
        match self {
            Self::Failed {
                target: t,
                attempt,
                failure,
                retry: Some(retry_ms),
                error,
            } => tracing::warn!(name: "corfedo_load_retry", node = node.id.as_str(),
                incarnation = %node.incarnation, kind = t.kind, tenant = %t.tenant,
                artifact = t.artifact.map(display), repository = t.repository,
                assignment_revision = t.assignment_revision,
                attempt, code = failure.code(), retry_ms, error = %error, "load failed; retrying"),
            Self::Failed {
                target: t,
                attempt,
                failure,
                retry: None,
                error,
            } => tracing::error!(name: "corfedo_load_failed", node = node.id.as_str(),
                incarnation = %node.incarnation, kind = t.kind, tenant = %t.tenant,
                artifact = t.artifact.map(display), repository = t.repository,
                assignment_revision = t.assignment_revision,
                attempt, code = failure.code(), error = %error, "load failed permanently"),
            Self::Recovered { target: t, attempt } => {
                tracing::info!(name: "corfedo_load_recovered",
                node = node.id.as_str(), incarnation = %node.incarnation, kind = t.kind,
                tenant = %t.tenant, artifact = t.artifact.map(display), repository = t.repository,
                assignment_revision = t.assignment_revision,
                attempt, "load recovered after a failed attempt")
            }
            Self::ModulesInstalled {
                target: t,
                builds,
                attempt,
                excluded,
            } => {
                for e in &excluded {
                    tracing::warn!(
                        name: "corfedo_module_records_excluded",
                        node = node.id.as_str(),
                        incarnation = %node.incarnation,
                        tenant = %t.tenant,
                        artifact = %e.reference.id(),
                        repository = e.reference.content().repository_id.get(),
                        code = e.failure.code(),
                        error = %e.error,
                        "partition 0 left out of the module index: its module records do not decode or exceed its declared share"
                    );
                }
                tracing::info!(name: "corfedo_module_index_installed", node = node.id.as_str(),
                    incarnation = %node.incarnation, tenant = %t.tenant, builds,
                    excluded = excluded.len(), attempt, "module index installed");
            }
        }
    }
}

/// The transfer reservation of a load and the bytes its downloads add to the cache: the bytes
/// of the artifacts it downloads. A shard in the cache and a module index rebuild download
/// nothing.
fn transfer(task: &Task, cached: &BTreeSet<ArtifactId>) -> (u64, u64) {
    let missing: u64 = task
        .references
        .iter()
        .filter(|a| !cached.contains(&a.id()))
        .map(|a| a.size_bytes())
        .sum();
    match task.key {
        Key::Shard(_) => (missing, missing),
        Key::Modules(_) => (0, 0),
    }
}

/// A load that admission did not admit, captured for its log entry: it needed `required` bytes
/// while the installed loads declared `declared`.
struct Shortfall {
    tenant: TenantId,
    artifact: Option<ArtifactId>,
    repository: Option<u64>,
    required: u64,
    declared: u64,
}

impl Shortfall {
    fn new(task: &Task, required: u64, declared: u64) -> Self {
        let (tenant, artifact, repository) = match &task.key {
            Key::Shard(id) => {
                let content = task.references[0].content();
                (
                    content.tenant_id,
                    Some(*id),
                    Some(content.repository_id.get()),
                )
            }
            Key::Modules(tenant) => (*tenant, None, None),
        };
        Self {
            tenant,
            artifact,
            repository,
            required,
            declared,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/search_module_rebuild.rs"]
mod module_rebuild_tests;
