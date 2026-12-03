//! Serialized authority checks and publication of complete build snapshots. Builds are keyed by
//! their pin, so a tenant may hold several builds of one repository.
use crate::superindex::{CompactionError, Segment, Superindex};
use corfedo_model::*;
use corfedo_shard::ShardReader;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    sync::{Arc, Mutex, RwLock},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub artifact: ArtifactReference,
    pub assignment_revision: AssignmentRevision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallToken {
    pub tenant: TenantId,
    pub snapshot_revision: PlacementSnapshotRevision,
    pub artifact: ArtifactReference,
    pub assignment_revision: AssignmentRevision,
}

/// Reader-associated superindex segment prepared before acquiring publication or node state locks.
/// Preparation grants no placement authority; installation checks the current token.
pub struct PreparedShard {
    reader: Arc<ShardReader>,
    segment: Segment,
}

impl PreparedShard {
    pub fn new(reader: Arc<ShardReader>) -> Self {
        let segment = Segment::single(reader.clone());
        Self { reader, segment }
    }

    /// The caller reserves the load's charge before opening the reader. The reader and segment
    /// must stay within the bytes the shard declares resident; the remainder is released when
    /// the charge drops.
    pub fn with_memory_charge(
        reader: ShardReader,
        charge: MemoryCharge,
    ) -> Result<Self, MemoryError> {
        let mut charge = charge;
        let reader_bytes = reader.memory_charge_bytes()?;
        let resident = reader.reference().resident_bytes();
        let reader =
            Arc::new(reader.with_memory_charge(charge.split(reader_bytes, MemoryClass::Reader)?)?);
        let segment = Segment::single(reader.clone());
        let segment_bytes = segment.memory_charge_bytes();
        if reader_bytes + segment_bytes > resident {
            return Err(MemoryError::Underestimated);
        }
        let segment = segment.with_charge(charge.split(segment_bytes, MemoryClass::Superindex)?)?;
        Ok(Self { reader, segment })
    }
}

#[derive(Clone)]
pub struct LoadedShard {
    pub ordinal: u32,
    pub reader: Arc<ShardReader>,
}

impl LoadedShard {
    pub fn reference(&self) -> &ArtifactReference {
        self.reader.reference()
    }
}

/// The placements of one authority revision, shared by every snapshot published under it.
#[derive(Default)]
struct Desired {
    revision: Option<PlacementSnapshotRevision>,
    placements: BTreeMap<ArtifactId, Placement>,
}

/// One build's loaded shards. A publication replaces only the builds it changes and shares the
/// others with the snapshot it replaces.
#[derive(Clone, Default)]
struct Build {
    /// Loaded shards by partition ordinal.
    parts: Vec<Option<LoadedShard>>,
    /// Once every partition is loaded: the shards in partition order and the build's validated
    /// (files, symbols, content bytes).
    active: Option<(Vec<LoadedShard>, (u64, u64, u64))>,
}

impl Build {
    fn totals(&self) -> (u64, u64, u64) {
        self.active
            .as_ref()
            .map_or((0, 0, 0), |(_, totals)| *totals)
    }
}

#[derive(Default)]
pub struct SearchSnapshot {
    desired: Arc<Desired>,
    builds: BTreeMap<BuildPin, Arc<Build>>,
    superindex: Superindex,
    files: u64,
    symbols: u64,
    bytes: u64,
}

impl SearchSnapshot {
    pub fn revision(&self) -> Option<PlacementSnapshotRevision> {
        self.desired.revision
    }

    /// A verified desired shard can be loaded before its complete repository is active.
    pub fn loaded_shard(&self, id: ArtifactId) -> Option<&LoadedShard> {
        let placement = self.desired.placements.get(&id)?;
        let partition = placement.artifact.partition()?.ordinal() as usize;
        self.builds
            .get(&BuildPin::from(placement.artifact.content()))?
            .parts
            .get(partition)?
            .as_ref()
            .filter(|s| s.reference() == &placement.artifact)
    }

    /// The active builds, each with its shards in partition order.
    pub fn active(&self) -> impl Iterator<Item = (&BuildPin, &[LoadedShard])> {
        self.builds.iter().filter_map(|(build, b)| {
            b.active
                .as_ref()
                .map(|(shards, _)| (build, shards.as_slice()))
        })
    }

    pub fn superindex(&self) -> &Superindex {
        &self.superindex
    }

    pub fn desired(&self) -> &BTreeMap<ArtifactId, Placement> {
        &self.desired.placements
    }

    /// The build's shards in partition order, when all of them are loaded.
    pub fn active_build(&self, build: &BuildPin) -> Option<&[LoadedShard]> {
        self.builds
            .get(build)?
            .active
            .as_ref()
            .map(|(shards, _)| shards.as_slice())
    }

    pub fn unavailable_builds(&self) -> impl Iterator<Item = BuildPin> + '_ {
        self.desired
            .placements
            .values()
            .map(|p| BuildPin::from(p.artifact.content()))
            .filter(|b| self.active_build(b).is_none())
    }

    pub fn numeric_totals(&self) -> (u64, u64, u64) {
        (self.files, self.symbols, self.bytes)
    }
}

/// Readers take the tenant lock only to clone a snapshot `Arc`. Writers serialize on
/// `publication`, prepare the next snapshot without the tenant lock, then replace it.
#[derive(Default)]
pub struct ShardRegistry {
    tenants: RwLock<BTreeMap<TenantId, Arc<SearchSnapshot>>>,
    publication: Mutex<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    #[error("stale placement authority")]
    StaleRevision,
    #[error("invalid or inconsistent placement set")]
    InvalidPlacement,
    #[error("artifact reader does not agree with placement")]
    InvalidReader,
    #[error("snapshot memory admission failed: {0}")]
    Memory(#[from] MemoryError),
}

impl ShardRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Prepare a new authority view without mutating readers held by existing requests.
    pub fn fork(&self) -> Self {
        Self {
            tenants: RwLock::new(self.tenants.read().expect("registry lock").clone()),
            publication: Mutex::default(),
        }
    }

    pub fn snapshot(&self, tenant: TenantId) -> Arc<SearchSnapshot> {
        self.tenants
            .read()
            .expect("registry lock")
            .get(&tenant)
            .cloned()
            .unwrap_or_default()
    }

    /// A full desired set fences removals even when no readers remain.
    pub fn set_desired(
        &self,
        tenant: TenantId,
        revision: PlacementSnapshotRevision,
        placements: Vec<Placement>,
    ) -> Result<Vec<InstallToken>, RegistryError> {
        if placements.len() > MAX_NODE_ASSIGNMENTS {
            return Err(RegistryError::InvalidPlacement);
        }
        let mut desired = BTreeMap::new();
        let mut builds: BTreeMap<BuildPin, (ContentIdentity, u32, BTreeSet<u32>)> = BTreeMap::new();
        for p in placements {
            let a = &p.artifact;
            if a.content().tenant_id != tenant
                || a.kind() != ArtifactKind::Shard
                || desired.contains_key(&a.id())
            {
                return Err(RegistryError::InvalidPlacement);
            }
            let part = a.partition().ok_or(RegistryError::InvalidPlacement)?;
            let build = builds
                .entry(BuildPin::from(a.content()))
                .or_insert_with(|| (a.content().clone(), part.count(), BTreeSet::new()));
            if build.0 != *a.content() || build.1 != part.count() || !build.2.insert(part.ordinal())
            {
                return Err(RegistryError::InvalidPlacement);
            }
            desired.insert(a.id(), p);
        }
        if builds
            .values()
            .any(|(_, n, parts)| parts.len() != *n as usize)
        {
            return Err(RegistryError::InvalidPlacement);
        }
        let _publication = self.publication.lock().expect("publication lock");
        let current = self.snapshot(tenant);
        if current.revision().is_some_and(|v| revision <= v) {
            return Err(RegistryError::StaleRevision);
        }
        for (id, p) in &desired {
            if current.desired().get(id).is_some_and(|old| {
                p.assignment_revision < old.assignment_revision
                    || (p.assignment_revision == old.assignment_revision
                        && p.artifact != old.artifact)
            }) {
                return Err(RegistryError::StaleRevision);
            }
        }
        // Loaded shards stay while their placement keeps the same artifact.
        let kept = |s: &LoadedShard| {
            desired
                .get(&s.reference().id())
                .is_some_and(|p| &p.artifact == s.reference())
        };
        let mut next_builds = BTreeMap::new();
        let mut removed = vec![];
        for (pin, build) in &current.builds {
            if build.parts.iter().flatten().all(kept) {
                next_builds.insert(*pin, build.clone());
                continue;
            }
            let mut parts = build.parts.clone();
            for slot in &mut parts {
                if slot.as_ref().is_some_and(|s| !kept(s)) {
                    removed.push(slot.take().expect("loaded shard").ordinal);
                }
            }
            if parts.iter().any(Option::is_some) {
                next_builds.insert(
                    *pin,
                    Arc::new(Build {
                        parts,
                        active: None,
                    }),
                );
            }
        }
        let mut superindex = current.superindex.clone();
        superindex.remove_all(&removed)?;
        if next_builds.is_empty() {
            superindex = Superindex::default();
        }
        let tokens = desired
            .values()
            .map(|p| InstallToken {
                tenant,
                snapshot_revision: revision,
                artifact: p.artifact.clone(),
                assignment_revision: p.assignment_revision,
            })
            .collect();
        let next = SearchSnapshot::new(
            Arc::new(Desired {
                revision: Some(revision),
                placements: desired,
            }),
            next_builds,
            superindex,
        );
        self.replace(tenant, next);
        Ok(tokens)
    }

    /// Prepare a superindex segment outside the registry lock, then check publication authority.
    pub fn install(
        &self,
        token: &InstallToken,
        reader: Arc<ShardReader>,
    ) -> Result<(), RegistryError> {
        self.install_prepared(token, PreparedShard::new(reader))
    }

    /// Publish prepared data only while its placement authority remains current.
    pub fn install_prepared(
        &self,
        token: &InstallToken,
        prepared: PreparedShard,
    ) -> Result<(), RegistryError> {
        self.install_batch(token.tenant, vec![(token.clone(), prepared)])
            .remove(0)
    }

    /// Publish several prepared shards of one tenant in a single snapshot. The snapshot
    /// replaces only the builds the batch changes and shares the others, so its cost follows
    /// the batch, not the tenant. Each shard is checked as by `install_prepared`; results follow
    /// input order. A failed publication fails every shard that passed its checks.
    pub fn install_batch(
        &self,
        tenant: TenantId,
        shards: Vec<(InstallToken, PreparedShard)>,
    ) -> Vec<Result<(), RegistryError>> {
        let _publication = self.publication.lock().expect("publication lock");
        let Some(current) = self
            .tenants
            .read()
            .expect("registry lock")
            .get(&tenant)
            .cloned()
        else {
            return vec![Err(RegistryError::StaleRevision); shards.len()];
        };
        let mut results = Vec::with_capacity(shards.len());
        let mut staged = vec![];
        for (token, prepared) in shards {
            match check(&current, tenant, &token, &prepared) {
                Ok(slot) => {
                    staged.push((slot, token.artifact.id(), prepared));
                    results.push(Ok(()));
                }
                Err(error) => results.push(Err(error)),
            }
        }
        if staged.is_empty() {
            return results;
        }
        match publish(&current, staged) {
            Ok(next) => self.replace(tenant, next),
            Err(error) => {
                for result in results.iter_mut().filter(|r| r.is_ok()) {
                    *result = Err(error);
                }
            }
        }
        results
    }

    fn replace(&self, tenant: TenantId, next: SearchSnapshot) {
        self.tenants
            .write()
            .expect("registry lock")
            .insert(tenant, Arc::new(next));
    }

    /// Compacts every segment of the tenant's superindex into one, with no reserve, on every
    /// available core.
    pub fn compact(&self, tenant: TenantId) -> Result<(), CompactionError> {
        let base = self.snapshot(tenant);
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let prepared = Self::prepare_compaction(&base, Compaction::Full, u64::MAX, threads)?;
        self.commit_compaction(tenant, prepared).map(|_| ())
    }

    /// Computes a compaction of `base` on up to `threads` threads without holding any registry
    /// lock. Its new segments stay within the one-shard segments of their live shards, and its
    /// reservation within `reserve`. A refused rewrite falls back to the live shards' one-shard
    /// segments.
    pub fn prepare_compaction(
        base: &Arc<SearchSnapshot>,
        compaction: Compaction,
        reserve: u64,
        threads: usize,
    ) -> Result<PreparedCompaction, CompactionError> {
        let index = &base.superindex;
        let (work, fallback) = match compaction {
            Compaction::Merge(inputs) => {
                let bound = base.one_shard_bytes(&inputs);
                let merged = index.merge(&inputs, bound, reserve, threads)?;
                (
                    PreparedWork::Merge(inputs, merged.into_iter().collect()),
                    false,
                )
            }
            Compaction::Rewrite(segment) => {
                let inputs = vec![segment];
                match index.merge(&inputs, base.one_shard_bytes(&inputs), reserve, threads) {
                    Ok(merged) => (
                        PreparedWork::Merge(inputs, merged.into_iter().collect()),
                        false,
                    ),
                    Err(e) if e.refused() => {
                        let readers = base.readers();
                        let singles =
                            index.singles(&inputs[0], |o| readers.get(&o).copied(), reserve)?;
                        (PreparedWork::Merge(inputs, singles), true)
                    }
                    Err(e) => return Err(e),
                }
            }
            Compaction::Full => {
                let bound = base.one_shard_bytes(index.segments());
                (
                    PreparedWork::Full(index.compact(bound, reserve, threads)?),
                    false,
                )
            }
        };
        Ok(PreparedCompaction {
            base: base.clone(),
            work,
            fallback,
        })
    }

    /// Applies a prepared compaction to the tenant's current snapshot, which may have changed
    /// since the compaction's base: shards installed or removed meanwhile are kept. Returns
    /// whether it was applied; it is not when the current superindex no longer contains the
    /// compacted segments.
    pub fn commit_compaction(
        &self,
        tenant: TenantId,
        prepared: PreparedCompaction,
    ) -> Result<bool, CompactionError> {
        let _publication = self.publication.lock().expect("publication lock");
        let current = self.snapshot(tenant);
        let (superindex, remap) = match prepared.work {
            PreparedWork::Merge(inputs, outputs) => {
                match current.superindex.replace_segments(&inputs, outputs) {
                    Some(superindex) => (superindex, None),
                    None => return Ok(false),
                }
            }
            PreparedWork::Full(compacted) => match current
                .superindex
                .rebase_compaction(&prepared.base.superindex, compacted)
            {
                Some((superindex, remap)) => (superindex, Some(remap)),
                None => return Ok(false),
            },
        };
        // A full compaction renumbers every live shard, so every build is rebuilt.
        let builds = match remap {
            None => current.builds.clone(),
            Some(remap) => {
                let renumber = |s: &LoadedShard| LoadedShard {
                    ordinal: match remap.get(s.ordinal as usize) {
                        Some(Some(new)) => *new,
                        _ => s.ordinal,
                    },
                    reader: s.reader.clone(),
                };
                current
                    .builds
                    .iter()
                    .map(|(pin, build)| {
                        let build = Build {
                            parts: build
                                .parts
                                .iter()
                                .map(|s| s.as_ref().map(renumber))
                                .collect(),
                            active: build.active.as_ref().map(|(shards, totals)| {
                                (shards.iter().map(renumber).collect(), *totals)
                            }),
                        };
                        (*pin, Arc::new(build))
                    })
                    .collect()
            }
        };
        let next = SearchSnapshot {
            desired: current.desired.clone(),
            builds,
            superindex,
            files: current.files,
            symbols: current.symbols,
            bytes: current.bytes,
        };
        self.replace(tenant, next);
        Ok(true)
    }
}

impl SearchSnapshot {
    /// The loaded shards' readers by ordinal.
    fn readers(&self) -> BTreeMap<u32, &Arc<ShardReader>> {
        self.builds
            .values()
            .flat_map(|b| b.parts.iter().flatten())
            .map(|s| (s.ordinal, &s.reader))
            .collect()
    }

    /// What the live shards of `segments` declare for their one-shard segments: their resident
    /// bytes less their readers, which stay charged whatever segment holds their keys.
    fn one_shard_bytes(&self, segments: &[Arc<Segment>]) -> u64 {
        let index = &self.superindex;
        let live: BTreeSet<u32> = segments
            .iter()
            .flat_map(|s| s.shard_ordinals().iter().copied())
            .filter(|o| index.is_live(*o))
            .collect();
        self.builds
            .values()
            .flat_map(|b| b.parts.iter().flatten())
            .filter(|s| live.contains(&s.ordinal))
            .map(|s| {
                s.reference()
                    .resident_bytes()
                    .saturating_sub(s.reader.memory_charge_bytes().unwrap_or(0))
            })
            .sum()
    }

    fn new(
        desired: Arc<Desired>,
        builds: BTreeMap<BuildPin, Arc<Build>>,
        superindex: Superindex,
    ) -> Self {
        let (mut files, mut symbols, mut bytes) = (0, 0, 0);
        for build in builds.values() {
            let (f, s, b) = build.totals();
            files += f;
            symbols += s;
            bytes += b;
        }
        Self {
            desired,
            builds,
            superindex,
            files,
            symbols,
            bytes,
        }
    }
}

/// A superindex compaction: a merge of some segments that keeps ordinals, a rewrite of one
/// segment without its removed shards, or a full compaction that merges every segment and
/// renumbers live shards densely.
pub enum Compaction {
    Merge(Vec<Arc<Segment>>),
    Rewrite(Arc<Segment>),
    Full,
}

pub struct PreparedCompaction {
    base: Arc<SearchSnapshot>,
    work: PreparedWork,
    fallback: bool,
}

impl PreparedCompaction {
    /// Whether a refused rewrite fell back to one-shard segments.
    pub fn fallback(&self) -> bool {
        self.fallback
    }
}

enum PreparedWork {
    /// Inputs and the segments that replace them.
    Merge(Vec<Arc<Segment>>, Vec<Arc<Segment>>),
    Full(Superindex),
}

/// A shard's place in its build: the build and its partition ordinal and count.
struct Slot {
    build: BuildPin,
    partition: u32,
    count: u32,
}

/// Checks one shard's placement authority and reader against `current`.
fn check(
    current: &SearchSnapshot,
    tenant: TenantId,
    token: &InstallToken,
    prepared: &PreparedShard,
) -> Result<Slot, RegistryError> {
    if token.tenant != tenant
        || current.revision() != Some(token.snapshot_revision)
        || !current
            .desired()
            .get(&token.artifact.id())
            .is_some_and(|p| {
                p.artifact == token.artifact && p.assignment_revision == token.assignment_revision
            })
    {
        return Err(RegistryError::StaleRevision);
    }
    if prepared.reader.reference() != &token.artifact {
        return Err(RegistryError::InvalidReader);
    }
    prepared
        .reader
        .header()
        .check_reference(&token.artifact)
        .map_err(|_| RegistryError::InvalidReader)?;
    let partition = token
        .artifact
        .partition()
        .ok_or(RegistryError::InvalidPlacement)?;
    Ok(Slot {
        build: BuildPin::from(token.artifact.content()),
        partition: partition.ordinal(),
        count: partition.count(),
    })
}

/// The snapshot after installing checked shards: their builds are copied and changed, the
/// superindex ordinal table is copied once for the batch's removals and insertions, and a build
/// whose partitions are now all loaded is validated and becomes active.
fn publish(
    current: &SearchSnapshot,
    staged: Vec<(Slot, ArtifactId, PreparedShard)>,
) -> Result<SearchSnapshot, RegistryError> {
    let mut touched: BTreeMap<BuildPin, Build> = BTreeMap::new();
    let mut removed = vec![];
    let mut segments = Vec::with_capacity(staged.len());
    let mut placed = Vec::with_capacity(staged.len());
    for (slot, id, PreparedShard { reader, segment }) in staged {
        let build = touched.entry(slot.build).or_insert_with(|| {
            current.builds.get(&slot.build).map_or_else(
                || Build {
                    parts: vec![None; slot.count as usize],
                    active: None,
                },
                |b| Build::clone(b),
            )
        });
        // A reloaded shard replaces its earlier segment.
        if let Some(old) = build.parts[slot.partition as usize].take() {
            removed.push(old.ordinal);
        }
        segments.push((id, segment));
        placed.push((slot, reader));
    }
    let mut superindex = current.superindex.clone();
    let ordinals = superindex.update(&removed, segments)?;
    for ((slot, reader), ordinal) in placed.into_iter().zip(ordinals) {
        touched.get_mut(&slot.build).expect("touched build").parts[slot.partition as usize] =
            Some(LoadedShard { ordinal, reader });
    }
    let mut builds = current.builds.clone();
    for (pin, mut build) in touched {
        build.active = if build.parts.iter().all(Option::is_some) {
            let shards: Vec<LoadedShard> = build.parts.iter().flatten().cloned().collect();
            let totals = match current.builds.get(&pin).and_then(|b| b.active.as_ref()) {
                // The same complete build reloaded keeps its validated totals.
                Some((old, totals))
                    if old
                        .iter()
                        .zip(&shards)
                        .all(|(a, b)| a.reference() == b.reference()) =>
                {
                    *totals
                }
                _ => validate(&shards)?,
            };
            Some((shards, totals))
        } else {
            None
        };
        builds.insert(pin, Arc::new(build));
    }
    Ok(SearchSnapshot::new(
        current.desired.clone(),
        builds,
        superindex,
    ))
}

/// Validates a complete immutable build once, including cross-partition paths, and returns its
/// (files, symbols, content bytes). Opening a shard checks that its paths ascend and that no file
/// lies under another of its files, so a build of one partition is valid. The paths of several
/// partitions are merged in order: an equal neighbour is a path two partitions hold, and a path
/// under a preceding path is a file under another file. Paths that a path starts with are
/// consecutive in path order, so a stack of them finds the conflict.
fn validate(shards: &[LoadedShard]) -> Result<(u64, u64, u64), RegistryError> {
    let totals = shards.iter().fold((0, 0, 0), |(f, s, b), shard| {
        let (files, symbols, bytes) = shard.reader.numeric_totals();
        (f + files, s + symbols, b + bytes)
    });
    if shards.len() < 2 {
        return Ok(totals);
    }
    let path = |shard: usize, file: u32| shards[shard].reader.file(file).path();
    let mut heap: BinaryHeap<Reverse<(&str, usize, u32)>> = shards
        .iter()
        .enumerate()
        .filter(|(_, s)| s.reader.file_count() > 0)
        .map(|(i, _)| Reverse((path(i, 0), i, 0)))
        .collect();
    let mut prefixes: Vec<&str> = Vec::new();
    while let Some(Reverse((current, shard, file))) = heap.pop() {
        while prefixes.last().is_some_and(|p| !current.starts_with(p)) {
            prefixes.pop();
        }
        if let Some(prefix) = prefixes.last()
            && (prefix.len() == current.len() || current.as_bytes()[prefix.len()] == b'/')
        {
            return Err(RegistryError::InvalidPlacement);
        }
        prefixes.push(current);
        if file + 1 < shards[shard].reader.file_count() {
            heap.push(Reverse((path(shard, file + 1), shard, file + 1)));
        }
    }
    Ok(totals)
}
