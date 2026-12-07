//! A tenant's module index: its loaded partition 0s and the segments that hold their modules,
//! and the view ranking reads. A module ranking reads the loaded builds a search pins, whichever
//! other builds the index holds; a segment may hold builds that are loaded but not pinned, and,
//! until a compaction rewrites it, builds that are no longer loaded. Per repository one loaded
//! build is chosen: the one with the greatest assignment revision, and among equal revisions the
//! greatest build. The chosen builds are the index's catalog and do not take part in ranking.
//!
//! Every loaded partition 0 declares its module share ([`ShardReader::module_share_bytes`]), a
//! bound on what its modules take in any merged segment. As for the superindex, a segment's
//! payload is charged its bytes and the shares of its loaded builds beyond them are the
//! tenant's slack, which funds the segments compactions build.
use crate::{
    segment::{BuildKey, Part, Segment, SegmentId},
    *,
};
use corfedo_compaction::one_budget;
use corfedo_model::*;
use corfedo_shard::ShardReader;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// UTF-8 bytes of a repository display name, at most. `EngineLimits.MaxRepositoryNameBytes` in
/// the protocol package ships this value.
pub const MAX_REPOSITORY_NAME_BYTES: usize = corfedo_shard::MODULE_NAME_LIMIT;
/// Checks a repository display name: 1 to 256 bytes without control characters.
pub fn check_repository_name(name: &str) -> Result<(), DiscoveryError> {
    if name.is_empty()
        || name.len() > MAX_REPOSITORY_NAME_BYTES
        || name.chars().any(char::is_control)
    {
        return Err(DiscoveryError::Artifact);
    }
    Ok(())
}

/// A loaded partition 0.
#[derive(Clone)]
pub(crate) struct Build {
    pub key: BuildKey,
    pub reader: Arc<ShardReader>,
    pub pin: BuildPin,
    pub revision: AssignmentRevision,
    /// The build's module share.
    pub declared: u64,
    /// The modules of the build's module index.
    pub modules: u32,
    /// Per field, the sum of its frequencies over the build's modules.
    pub field_tokens: [u64; corfedo_shard::MODULE_FIELDS],
    /// The repository name the build's module index holds.
    pub name: Arc<RepositoryName>,
}

impl Build {
    pub fn index(&self) -> corfedo_shard::ModuleIndex<'_> {
        self.reader
            .module_index()
            .expect("a partition 0's module index")
    }
}

/// Identifies a module index's set of loaded builds: installs, removals and changed assignment
/// revisions give an index a new one; compactions keep it. Identifiers are not reused within the
/// process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildSetId(u64);

impl BuildSetId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A repository name and the parts of it a module text can name.
pub(crate) struct RepositoryName {
    pub name: String,
    /// Distinct analyzed terms of the name's last segment.
    pub leaf: Vec<String>,
    /// The name before the leaf; repositories with the same namespace share an organization.
    /// Empty for a name of one segment.
    pub namespace: Arc<str>,
    /// Distinct analyzed terms of the organization: the segment before the leaf (the owner or
    /// the group the repository is directly in). A host or a parent group is not a name part.
    pub organization: Vec<String>,
}

impl RepositoryName {
    fn of(index: corfedo_shard::ModuleIndex<'_>) -> Self {
        let name = index.repository_name().to_owned();
        let (namespace, _) = name.rsplit_once('/').unwrap_or(("", &name));
        Self {
            namespace: namespace.into(),
            leaf: index.leaf_terms().map(str::to_owned).collect(),
            organization: index.organization_terms().map(str::to_owned).collect(),
            name,
        }
    }
}

/// The slot of a segment part whose build is not loaded.
const NOT_LOADED: u32 = u32::MAX;

/// What ranking and the catalog read: the builds of pins, the builds of name terms and the
/// chosen builds, each a position in the snapshot's builds. Bookkeeping bounded by the node's
/// assignments, kept outside the managed budget in the node's memory headroom.
#[derive(Default)]
pub(crate) struct View {
    /// Per build pin, in pin order, its loaded build: of several with one pin, the one with the
    /// greatest assignment revision, then key.
    pub pinned: Vec<(BuildPin, u32)>,
    /// Per term, the loaded builds whose leaf or organization has it, in key order.
    pub names: HashMap<String, Vec<u32>>,
    /// The chosen builds, in repository-id order.
    pub chosen: Vec<u32>,
    /// The chosen builds' modules.
    pub modules: u64,
}

/// A tenant's module index. Snapshots are immutable and share their builds and segments.
#[derive(Clone)]
pub struct DiscoverySnapshot {
    tenant: TenantId,
    /// The loaded builds in key order; the view and the slots name a build by its position.
    pub(crate) builds: Arc<Vec<Build>>,
    artifacts: Arc<BTreeMap<ArtifactId, BuildKey>>,
    pub(crate) segments: Vec<Segment>,
    /// Per part of each segment, in segment and part order, the position of its build in
    /// `builds`, or [`NOT_LOADED`].
    slots: Arc<[u32]>,
    set: BuildSetId,
    pub(crate) view: Arc<View>,
}

impl std::fmt::Debug for DiscoverySnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoverySnapshot")
            .field("tenant", &self.tenant)
            .field("builds", &self.builds.len())
            .field("segments", &self.segments.len())
            .field("modules", &self.view.modules)
            .finish_non_exhaustive()
    }
}

impl DiscoverySnapshot {
    /// An index without builds.
    pub fn new(tenant: TenantId) -> Self {
        Self {
            tenant,
            builds: Arc::default(),
            artifacts: Arc::default(),
            segments: vec![],
            slots: Arc::default(),
            set: BuildSetId::next(),
            view: Arc::default(),
        }
    }

    /// Removes the loaded partition 0s `removed` (others are ignored), sets the assignment
    /// revisions `revised` of loaded ones and adds one-build segments ([`Segment::build`]) of
    /// partition 0s of this tenant at their assignment revisions. A partition 0 added again
    /// replaces its earlier build. Segments left without loaded builds are dropped.
    pub fn update(
        &self,
        removed: &[ArtifactId],
        revised: &[(ArtifactId, AssignmentRevision)],
        inserted: Vec<(AssignmentRevision, Segment)>,
    ) -> Result<Self, DiscoveryError> {
        let mut artifacts = BTreeMap::clone(&self.artifacts);
        // The builds that change, by key: a removed one maps to none.
        let mut changed: BTreeMap<BuildKey, Option<Build>> = BTreeMap::new();
        for id in removed {
            if let Some(key) = artifacts.remove(id) {
                changed.insert(key, None);
            }
        }
        let mut added = vec![];
        for (revision, segment) in inserted {
            let (Some(key), Some(reader)) = (segment.build_key(), segment.reader()) else {
                return Err(DiscoveryError::Invalid("one-build segment"));
            };
            let content = reader.reference().content();
            if content.tenant_id != self.tenant {
                return Err(DiscoveryError::Invalid("module index tenant"));
            }
            let id = reader.reference().id();
            let index = reader.module_index().ok_or(DiscoveryError::Artifact)?;
            if let Some(earlier) = artifacts.insert(id, key) {
                changed.insert(earlier, None);
            }
            changed.insert(
                key,
                Some(Build {
                    key,
                    reader: reader.clone(),
                    pin: BuildPin::from(content),
                    revision,
                    declared: reader.module_share_bytes(),
                    modules: index.module_count(),
                    field_tokens: index.field_tokens(),
                    name: Arc::new(RepositoryName::of(index)),
                }),
            );
            added.push(segment);
        }
        for (id, revision) in revised {
            let Some(&key) = artifacts.get(id) else {
                continue;
            };
            let build = changed
                .entry(key)
                .or_insert_with(|| self.build(&key).cloned());
            if let Some(build) = build {
                build.revision = *revision;
            }
        }
        // Both ascend by key: the unchanged builds and the changed ones merge in key order.
        let mut builds = Vec::with_capacity(self.builds.len() + added.len());
        let mut changes = changed.into_iter().peekable();
        for build in self.builds.iter() {
            while let Some((_, change)) = changes.next_if(|(key, _)| *key < build.key) {
                builds.extend(change);
            }
            match changes.next_if(|(key, _)| *key == build.key) {
                Some((_, change)) => builds.extend(change),
                None => builds.push(build.clone()),
            }
        }
        builds.extend(changes.filter_map(|(_, change)| change));
        let mut segments: Vec<Segment> = self
            .segments
            .iter()
            .filter(|s| s.each_part().any(|p| position(&builds, &p.build).is_some()))
            .cloned()
            .collect();
        segments.extend(added);
        Ok(Self {
            tenant: self.tenant,
            view: Arc::new(view(&builds)),
            slots: slots(&builds, &segments),
            builds: Arc::new(builds),
            artifacts: Arc::new(artifacts),
            segments,
            set: BuildSetId::next(),
        })
    }

    /// The loaded build `key`.
    pub(crate) fn build(&self, key: &BuildKey) -> Option<&Build> {
        position(&self.builds, key).map(|i| &self.builds[i])
    }

    /// Each segment with the slots of its parts.
    pub(crate) fn segment_slots(&self) -> impl Iterator<Item = (&Segment, &[u32])> {
        let mut at = 0;
        self.segments.iter().map(move |segment| {
            let slots = &self.slots[at..at + segment.part_count()];
            at += slots.len();
            (segment, slots)
        })
    }

    pub fn tenant_id(&self) -> TenantId {
        self.tenant
    }

    /// The chosen builds, one per repository in ascending repository id.
    pub fn builds(&self) -> Vec<BuildPin> {
        (self.view.chosen.iter())
            .map(|&b| self.builds[b as usize].pin)
            .collect()
    }

    /// The loaded partition 0s with their assignment revisions.
    pub fn loaded(&self) -> impl Iterator<Item = (ArtifactId, AssignmentRevision)> + '_ {
        (self.artifacts.iter()).map(|(id, key)| {
            let build = self.build(key).expect("a loaded partition 0's build");
            (*id, build.revision)
        })
    }

    /// Whether the partition 0 `id` is loaded in the index.
    pub fn contains(&self, id: ArtifactId) -> bool {
        self.artifacts.contains_key(&id)
    }

    /// The chosen builds' modules.
    pub fn module_count(&self) -> u64 {
        self.view.modules
    }

    pub fn repository_count(&self) -> usize {
        self.view.chosen.len()
    }

    /// The name of each repository with a chosen build, as its chosen build holds it.
    pub fn catalog(&self) -> BTreeMap<RepositoryId, String> {
        (self.view.chosen.iter())
            .map(|&b| &self.builds[b as usize])
            .map(|b| (b.pin.repository_id, b.name.name.clone()))
            .collect()
    }

    /// The index's set of loaded builds.
    pub fn build_set(&self) -> BuildSetId {
        self.set
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// What the segments' payloads are charged.
    pub fn segment_bytes(&self) -> u64 {
        self.segments.iter().map(Segment::memory_charge_bytes).sum()
    }

    /// The loaded builds of `segment`.
    pub fn live_builds(&self, segment: &Segment) -> usize {
        (segment.parts().iter())
            .filter(|p| self.is_loaded(p))
            .count()
    }

    /// The builds `segment` holds, loaded or not.
    pub fn segment_builds(&self, segment: &Segment) -> usize {
        segment.part_count()
    }

    /// What the loaded builds of `segment` declare.
    pub fn live_declared(&self, segment: &Segment) -> u64 {
        (segment.parts().iter())
            .filter_map(|p| self.build(&p.build))
            .map(|b| b.declared)
            .sum()
    }

    /// What the loaded builds of `segment` declare beyond the bytes its payload is charged: the
    /// slack that keeps their shares funded until a merge needs it.
    pub fn slack(&self, segment: &Segment) -> u64 {
        self.live_declared(segment)
            .saturating_sub(segment.memory_charge_bytes())
    }

    /// The bytes of `segment` beyond what its loaded builds declare: what a rewrite without its
    /// removed builds frees in managed memory.
    pub fn overhang(&self, segment: &Segment) -> u64 {
        segment
            .memory_charge_bytes()
            .saturating_sub(self.live_declared(segment))
    }

    /// The slack of every segment.
    pub fn slack_bytes(&self) -> u64 {
        self.segments.iter().map(|s| self.slack(s)).sum()
    }

    /// The bytes `segment`'s loaded builds take in a segment they are merged into, at most:
    /// what they declare, or a merged segment's own bytes when they are fewer.
    pub fn merge_bytes(&self, segment: &Segment) -> u64 {
        if segment.is_build() {
            self.live_declared(segment)
        } else {
            segment
                .memory_charge_bytes()
                .min(self.live_declared(segment))
        }
    }

    /// This index's segments that hold the payloads of `segments`, in their order, or none when
    /// one of them is no longer present.
    pub fn resolve(&self, segments: &[Segment]) -> Option<Vec<Segment>> {
        let positions = self.positions();
        segments
            .iter()
            .map(|s| positions.get(&s.id()).map(|&p| self.segments[p].clone()))
            .collect()
    }

    pub(crate) fn positions(&self) -> BTreeMap<SegmentId, usize> {
        (self.segments.iter().enumerate())
            .map(|(i, s)| (s.id(), i))
            .collect()
    }

    /// Whether new segments `segments` and their `slack` can join this index, whose tenant's
    /// slack is `tenant_slack`: either nothing is charged, or every segment is and every charge
    /// belongs to one budget. An index's segments are all charged or all uncharged, so its first
    /// segment stands for them.
    pub fn admits(
        &self,
        segments: &[&Segment],
        slack: &[MemoryCharge],
        tenant_slack: Option<&MemoryCharge>,
    ) -> bool {
        let guards: Vec<_> = (segments.iter().copied())
            .chain(self.segments.first())
            .map(|s| s.payload.charge())
            .collect();
        let charged: Vec<&MemoryCharge> = guards.iter().filter_map(|g| g.as_ref()).collect();
        if charged.is_empty() {
            return slack.is_empty() && tenant_slack.is_none();
        }
        let charges: Vec<&MemoryCharge> = (charged.iter().copied())
            .chain(slack)
            .chain(tenant_slack)
            .collect();
        charged.len() == guards.len() && one_budget(&charges)
    }

    /// Whether a segment's part is a loaded build.
    pub(crate) fn is_loaded(&self, part: &Part) -> bool {
        self.build(&part.build).is_some()
    }

    /// The index with its segments replaced, keeping builds and view.
    pub(crate) fn with_segments(&self, segments: Vec<Segment>) -> Self {
        Self {
            tenant: self.tenant,
            builds: self.builds.clone(),
            artifacts: self.artifacts.clone(),
            slots: slots(&self.builds, &segments),
            segments,
            set: self.set,
            view: self.view.clone(),
        }
    }
}

/// The position of the build `key` in `builds`, which ascend by key.
fn position(builds: &[Build], key: &BuildKey) -> Option<usize> {
    builds.binary_search_by_key(key, |b| b.key).ok()
}

/// The slots of the parts of `segments` over `builds`.
fn slots(builds: &[Build], segments: &[Segment]) -> Arc<[u32]> {
    (segments.iter().flat_map(Segment::each_part))
        .map(|p| position(builds, &p.build).map_or(NOT_LOADED, slot))
        .collect()
}

/// The slot of the build at `position`.
fn slot(position: usize) -> u32 {
    u32::try_from(position)
        .ok()
        .filter(|&s| s != NOT_LOADED)
        .expect("loaded builds fit a slot")
}

/// The view of `builds`, which ascend by key: the build of each pin and of each name term, and
/// per repository the loaded build with the greatest assignment revision, and among equal
/// revisions the greatest build.
fn view(builds: &[Build]) -> View {
    let mut view = View::default();
    // The builds in pin, revision and key order.
    let mut order: Vec<(BuildPin, AssignmentRevision, u32)> = Vec::with_capacity(builds.len());
    for (position, build) in builds.iter().enumerate() {
        let position = slot(position);
        order.push((build.pin, build.revision, position));
        for term in build.name.leaf.iter().chain(&build.name.organization) {
            match view.names.get_mut(term.as_str()) {
                Some(positions) if positions.last() == Some(&position) => {}
                Some(positions) => positions.push(position),
                None => {
                    view.names.insert(term.clone(), vec![position]);
                }
            }
        }
    }
    order.sort_unstable();
    for repository in order.chunk_by(|a, b| a.0.repository_id == b.0.repository_id) {
        // Of equal revisions and builds, the first key.
        let mut best = repository[0];
        for entry in &repository[1..] {
            if (best.1, best.0.build) < (entry.1, entry.0.build) {
                best = *entry;
            }
        }
        view.chosen.push(best.2);
        view.modules += u64::from(builds[best.2 as usize].modules);
        // Of one pin, the last has the greatest revision, then key.
        for pin in repository.chunk_by(|a, b| a.0 == b.0) {
            let (pin, _, position) = pin[pin.len() - 1];
            view.pinned.push((pin, position));
        }
    }
    view
}
