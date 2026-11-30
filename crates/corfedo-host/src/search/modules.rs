//! The per-tenant module index: built from the module records of the loaded partition 0s, one
//! build per repository, rebuilt after a partition 0 is installed or withdrawn, and served beside
//! the shard registry.
use super::load_error::LoadFailure;
use super::{Key, LoadState, Node, Serving, State, Task};
use anyhow::{Context, Result};
use corfedo_discovery::index::{
    DiscoverySnapshot, MODULE_INDEX_BASE_BYTES, ModuleRecords, SnapshotBuilder,
    module_index_budget, module_index_envelope,
};
use corfedo_model::*;
use corfedo_search::registry::{SearchSnapshot, ShardRegistry};
use corfedo_shard::ShardReader;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
};

/// What a loaded partition 0 keeps charged for the module index beside its reader and one-shard
/// segment, as its artifact declares: twice its build's module share, for the index in service
/// and its replacement during a rebuild.
pub(super) struct ModuleShare {
    /// The build's module share, half of what is kept.
    share: u64,
    /// Bytes of the build's module records payload.
    payload: u64,
    _charge: MemoryCharge,
}

/// Splits from a partition 0's load charge what its artifact declares beyond its reader and
/// one-shard segment; the load fails with `load-memory-estimate` when it declares less than
/// those. The load does not decode the records: a rebuild checks their share against half of
/// what is kept. Another partition keeps nothing.
pub(super) fn module_share(
    reader: &ShardReader,
    memory: &mut MemoryCharge,
) -> Result<Option<Arc<ModuleShare>>, MemoryError> {
    if reader.header().partition.is_none_or(|p| p.ordinal() != 0) {
        return Ok(None);
    }
    let shard = reader.memory_charge_bytes()?
        + reader.one_shard_segment_bytes()
        + corfedo_shard::SEGMENT_FIXED_BYTES;
    let kept = reader
        .reference()
        .resident_bytes()
        .checked_sub(shard)
        .ok_or(MemoryError::Underestimated)?;
    Ok(Some(Arc::new(ModuleShare {
        share: kept / 2,
        payload: reader.module_records().len() as u64,
        _charge: memory.split(kept, MemoryClass::Modules)?,
    })))
}

/// A tenant's module index. It holds the module shares of the partition 0s its rebuild chose and
/// the base slack of an index, so they stay charged while the node or a request holds it.
pub struct ModuleIndex {
    snapshot: DiscoverySnapshot,
    _shares: Vec<Arc<ModuleShare>>,
    _base: MemoryCharge,
}

impl ModuleIndex {
    /// The index, built from module records; its builds are the chosen partition 0s whose
    /// records decode.
    pub fn snapshot(&self) -> &DiscoverySnapshot {
        &self.snapshot
    }
}

/// The node's state of a tenant's module index. Its rebuilds are the tenant's `Key::Modules`
/// task.
pub(super) struct Modules {
    /// Loaded partition 0s with their assignment revision and module share.
    pub shares: BTreeMap<ArtifactId, (AssignmentRevision, Arc<ModuleShare>)>,
    /// Loaded partition 0s a rebuild left out, which no index takes: their module records do
    /// not decode, or exceed the share they declare.
    pub excluded: BTreeMap<ArtifactId, super::LoadFailure>,
    /// Whether a partition 0 was installed or withdrawn after the running rebuild took its
    /// inputs.
    pub stale: bool,
    /// The shard loads of the tenant's first assignment snapshot that have not ended; none once
    /// they all have. No rebuild starts before.
    pub first_loads: Option<BTreeSet<ArtifactId>>,
    /// Why the last rebuild was refused or failed while no index is in service.
    pub first_failure: Option<super::LoadFailure>,
    /// Whether the last rebuild was refused for memory capacity; cleared when a rebuild succeeds.
    pub refused: bool,
    /// The index the one in service replaced, until its last holder drops it. No rebuild starts
    /// before, so at most two indexes hold a build's module share.
    pub replaced: Weak<ModuleIndex>,
}

/// A rebuild's input: per repository the chosen partition 0, in repository-id order.
pub(super) struct ModuleInputs {
    builds: Vec<ModuleInput>,
    /// The rebuild's charge ([`module_index_envelope`]).
    pub envelope: u64,
}

struct ModuleInput {
    pin: BuildPin,
    artifact: ArtifactReference,
    reader: Arc<ShardReader>,
    share: Arc<ModuleShare>,
}

/// Per repository with a loaded partition 0, the one with the greatest assignment revision, and
/// among equal revisions the greatest build. Partition 0s whose records did not decode take no
/// part.
fn inputs(snapshot: &SearchSnapshot, modules: &Modules) -> ModuleInputs {
    let mut chosen: BTreeMap<
        RepositoryId,
        ((AssignmentRevision, BuildAttemptIdentity), ModuleInput),
    > = BTreeMap::new();
    for (id, placement) in snapshot.desired() {
        let (Some(loaded), Some((_, share))) = (snapshot.loaded_shard(*id), modules.shares.get(id))
        else {
            continue;
        };
        if modules.excluded.contains_key(id) {
            continue;
        }
        let pin = BuildPin::from(placement.artifact.content());
        let rank = (placement.assignment_revision, pin.build);
        if chosen
            .get(&pin.repository_id)
            .is_some_and(|(best, _)| *best >= rank)
        {
            continue;
        }
        let input = ModuleInput {
            pin,
            artifact: placement.artifact.clone(),
            reader: loaded.reader.clone(),
            share: share.clone(),
        };
        chosen.insert(pin.repository_id, (rank, input));
    }
    let builds: Vec<_> = chosen.into_values().map(|(_, input)| input).collect();
    let envelope = module_index_envelope(builds.iter().map(|b| (b.share.payload, b.share.share)));
    ModuleInputs { builds, envelope }
}

/// Queues a rebuild of the tenant's index after a partition 0 was installed or withdrawn: a new
/// one after an index or a terminal failure, another after the running one.
fn invalidate(tasks: &mut BTreeMap<Key, Task>, modules: &mut Modules, tenant: TenantId) {
    let Some(task) = tasks.get_mut(&Key::Modules(tenant)) else {
        return;
    };
    match task.state {
        LoadState::Installed | LoadState::Failed => {
            task.state = LoadState::Queued;
            task.attempts = 0;
            task.failure = None;
            task.retry_at = tokio::time::Instant::now();
        }
        LoadState::Running => modules.stale = true,
        _ => {}
    }
}

/// Records an installed partition 0 and its module share.
pub(super) fn installed(
    s: &mut State,
    tenant: TenantId,
    id: ArtifactId,
    revision: AssignmentRevision,
    share: Arc<ModuleShare>,
) {
    let State { tasks, modules, .. } = s;
    let Some(m) = modules.get_mut(&tenant) else {
        return;
    };
    m.shares.insert(id, (revision, share));
    m.excluded.remove(&id);
    invalidate(tasks, m, tenant);
}

/// After a set is applied: keeps the state of the tenants that have a module index task,
/// starting it for new ones from the shard loads of this set, and invalidates an index whose
/// loaded partition 0s were withdrawn or placed at another assignment revision.
pub(super) fn reconcile(s: &mut State, registry: &ShardRegistry) {
    let State { tasks, modules, .. } = s;
    modules.retain(|tenant, _| tasks.contains_key(&Key::Modules(*tenant)));
    let mut loads: BTreeMap<TenantId, BTreeSet<ArtifactId>> = BTreeMap::new();
    for (key, task) in tasks.iter() {
        if let Key::Shard(id) = key {
            loads
                .entry(task.references[0].content().tenant_id)
                .or_default()
                .insert(*id);
        }
    }
    let tenants: Vec<TenantId> = tasks
        .keys()
        .filter_map(|key| match key {
            Key::Modules(tenant) => Some(*tenant),
            _ => None,
        })
        .collect();
    for tenant in tenants {
        let m = modules.entry(tenant).or_insert_with(|| Modules {
            shares: BTreeMap::new(),
            excluded: BTreeMap::new(),
            stale: false,
            first_loads: Some(loads.remove(&tenant).unwrap_or_default()),
            first_failure: None,
            refused: false,
            replaced: Weak::new(),
        });
        let snapshot = registry.snapshot(tenant);
        let mut changed = false;
        m.shares.retain(|id, (revision, _)| {
            let Some(placement) = snapshot
                .desired()
                .get(id)
                .filter(|_| snapshot.loaded_shard(*id).is_some())
            else {
                changed = true;
                return false;
            };
            if placement.assignment_revision != *revision {
                *revision = placement.assignment_revision;
                changed = true;
            }
            true
        });
        m.excluded
            .retain(|id, _| snapshot.loaded_shard(*id).is_some());
        if changed {
            invalidate(tasks, m, tenant);
        }
    }
}

/// Gives each queued rebuild that may start its inputs, from the loaded shards now: once the
/// loads of the tenant's first assignment snapshot have ended and the index the one in service
/// replaced is dropped. The others have none and wait.
pub(super) fn prepare_rebuilds(s: &mut State, serving: &Serving) {
    let State { tasks, modules, .. } = s;
    for (tenant, m) in modules.iter_mut() {
        if let Some(loads) = &mut m.first_loads {
            loads.retain(|id| tasks.get(&Key::Shard(*id)).is_some_and(Task::pending));
            if loads.is_empty() {
                m.first_loads = None;
            }
        }
        let Some(task) = tasks.get_mut(&Key::Modules(*tenant)) else {
            continue;
        };
        task.modules = (matches!(task.state, LoadState::Queued | LoadState::Retrying)
            && m.first_loads.is_none()
            && m.replaced.strong_count() == 0)
            .then(|| Arc::new(inputs(&serving.search.registry().snapshot(*tenant), m)));
        // The inputs are the loaded shards current when a rebuild starts in this pass.
        if task.modules.is_some() {
            m.stale = false;
        }
    }
}

/// A rebuild's index and the partition 0s it left out because their records do not decode or
/// exceed their declared share.
pub(super) struct Rebuilt {
    pub index: ModuleIndex,
    pub excluded: Vec<Excluded>,
}

impl Node {
    /// Builds the tenant's module index from the task's inputs, one repository at a time in
    /// repository-id order. The rebuild holds its envelope for the whole build; the builder keeps
    /// the index within the module shares of its builds and the base slack, which is split from
    /// the rebuild's charge to stay with the index. An input whose decoded records do not decode or
    /// exceed the share its partition 0 declares is left out, so the builder only gets records
    /// within the shares its budget counted.
    pub(super) fn rebuild_modules(
        &self,
        task: &Task,
        tenant: TenantId,
        mut memory: MemoryCharge,
    ) -> Result<Box<Rebuilt>> {
        let inputs = task.modules.clone().context("module index inputs")?;
        let budget = module_index_budget(inputs.builds.iter().map(|b| b.share.share));
        let mut builder = SnapshotBuilder::for_records(
            tenant,
            Some(usize::try_from(budget).unwrap_or(usize::MAX)),
            &task.cancel,
        )?;
        let mut excluded = vec![];
        for input in &inputs.builds {
            anyhow::ensure!(!task.cancel.is_cancelled(), "module index cancelled");
            match ModuleRecords::from_shard(&input.reader) {
                // Records beyond the declared share would take the budget of other builds.
                Ok(Some(records)) if records.resident_bytes() > input.share.share => {
                    excluded.push(Excluded::new(
                        &input.artifact,
                        anyhow::Error::new(MemoryError::Underestimated)
                            .context("module records exceed their declared share"),
                    ))
                }
                Ok(Some(records)) => builder.add_records(input.pin, records)?,
                Ok(None) => anyhow::bail!("module records outside partition 0"),
                Err(error) => excluded.push(Excluded::new(&input.artifact, error.into())),
            }
        }
        let snapshot = builder.finish()?;
        tracing::debug!(name: "corfedo_module_index_prepared", tenant = %tenant,
            builds = snapshot.builds().len(), retained = snapshot.memory_charge_bytes(),
            "module index prepared");
        let base = memory.split(MODULE_INDEX_BASE_BYTES, MemoryClass::Modules)?;
        drop(memory);
        Ok(Box::new(Rebuilt {
            index: ModuleIndex {
                snapshot,
                // The shares the budget counted, also of inputs left out.
                _shares: inputs.builds.iter().map(|b| b.share.clone()).collect(),
                _base: base,
            },
            excluded,
        }))
    }

    /// Puts a rebuilt index in service. Partition 0s it left out are not taken again; when one of
    /// them was its repository's choice and the repository has another loaded partition 0, another
    /// rebuild follows. Returns the excluded partition 0s.
    pub(super) fn install_modules(
        &self,
        s: &mut State,
        task: &Task,
        tenant: TenantId,
        rebuilt: Rebuilt,
    ) -> Vec<Excluded> {
        let Rebuilt { index, excluded } = rebuilt;
        let index = Arc::new(index);
        let previous = self.serving().modules.get(&tenant).cloned();
        self.publish_serving(s, |v| {
            v.modules.insert(tenant, index);
        });
        let snapshot = self.serving().search.registry().snapshot(tenant);
        let State { tasks, modules, .. } = s;
        let m = modules.get_mut(&tenant).expect("module index state");
        m.replaced = previous.as_ref().map_or_else(Weak::new, Arc::downgrade);
        drop(previous);
        for e in &excluded {
            m.excluded.insert(e.reference.id(), e.failure);
        }
        let repositories: BTreeSet<RepositoryId> = excluded
            .iter()
            .map(|e| e.reference.content().repository_id)
            .collect();
        let another = snapshot.desired().iter().any(|(id, p)| {
            repositories.contains(&p.artifact.content().repository_id)
                && m.shares.contains_key(id)
                && !m.excluded.contains_key(id)
                && snapshot.loaded_shard(*id).is_some()
        });
        m.first_failure = None;
        m.refused = false;
        let t = tasks.get_mut(&task.key).expect("task");
        t.failure = None;
        t.modules = None;
        if m.stale || another {
            t.state = LoadState::Queued;
            t.attempts = 0;
            t.retry_at = tokio::time::Instant::now();
        } else {
            t.state = LoadState::Installed;
        }
        m.stale = false;
        excluded
    }
}

/// A partition 0 left out of the module index: its module records do not decode or exceed its
/// declared share.
pub(super) struct Excluded {
    pub(super) reference: ArtifactReference,
    pub(super) failure: LoadFailure,
    /// The error chain, for the node log only; readiness reports the sanitized failure.
    pub(super) error: String,
}

impl Excluded {
    fn new(reference: &ArtifactReference, error: anyhow::Error) -> Self {
        Self {
            reference: reference.clone(),
            failure: LoadFailure::classify(&error),
            error: format!("{error:#}"),
        }
    }
}
