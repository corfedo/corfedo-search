//! A tenant's module index: its loaded partition 0s and the segments that hold their modules,
//! and the view ranking reads. Per repository one loaded build is chosen: the one with the
//! greatest assignment revision, and among equal revisions the greatest build. Ranking reads
//! the chosen builds only; a segment may also hold builds that are loaded but not chosen, and,
//! until a compaction rewrites it, builds that are no longer loaded.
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
    collections::BTreeMap,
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
    pub reader: Arc<ShardReader>,
    pub pin: BuildPin,
    pub revision: AssignmentRevision,
    /// The build's module share.
    pub declared: u64,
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

/// A chosen build: its partition 0 and the ordinal of its first module. Modules are numbered in
/// (repository id, path) order over the chosen builds; that ordinal breaks score ties.
pub(crate) struct Chosen {
    pub pin: BuildPin,
    pub reader: Arc<ShardReader>,
    pub base: u64,
}

impl Chosen {
    pub fn index(&self) -> corfedo_shard::ModuleIndex<'_> {
        self.reader
            .module_index()
            .expect("a partition 0's module index")
    }
}

pub(crate) struct Repository {
    pub name: String,
    /// Distinct analyzed terms of the name's last segment.
    pub leaf: Vec<String>,
    /// The name before the leaf; repositories with the same namespace share an organization.
    /// Empty for a name of one segment.
    pub namespace: String,
    /// Distinct analyzed terms of the organization: the segment before the leaf (the owner or
    /// the group the repository is directly in). A host or a parent group is not a name part.
    pub organization: Vec<String>,
}

/// What ranking reads: the chosen builds, their statistics and names. Bookkeeping bounded by
/// the node's assignments, kept outside the managed budget in the node's memory headroom.
#[derive(Default)]
pub(crate) struct View {
    /// In repository-id order.
    pub chosen: Vec<Chosen>,
    pub chosen_of: BTreeMap<BuildKey, usize>,
    /// The chosen builds' modules.
    pub modules: u64,
    /// Per field, the sum of its frequencies over the chosen builds.
    pub field_tokens: [u64; corfedo_shard::MODULE_FIELDS],
    pub repositories: BTreeMap<RepositoryId, Repository>,
    /// The repositories whose leaf or organization has the term.
    pub names: BTreeMap<String, Vec<RepositoryId>>,
}

/// A tenant's module index. Snapshots are immutable and share their builds and segments.
#[derive(Clone)]
pub struct DiscoverySnapshot {
    tenant: TenantId,
    pub(crate) builds: Arc<BTreeMap<BuildKey, Build>>,
    artifacts: Arc<BTreeMap<ArtifactId, BuildKey>>,
    pub(crate) segments: Vec<Segment>,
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
        let mut builds = BTreeMap::clone(&self.builds);
        let mut artifacts = BTreeMap::clone(&self.artifacts);
        let remove = |artifacts: &mut BTreeMap<ArtifactId, BuildKey>,
                      builds: &mut BTreeMap<BuildKey, Build>,
                      id: &ArtifactId| {
            if let Some(key) = artifacts.remove(id) {
                builds.remove(&key);
            }
        };
        for id in removed {
            remove(&mut artifacts, &mut builds, id);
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
            remove(&mut artifacts, &mut builds, &id);
            artifacts.insert(id, key);
            builds.insert(
                key,
                Build {
                    reader: reader.clone(),
                    pin: BuildPin::from(content),
                    revision,
                    declared: reader.module_share_bytes(),
                },
            );
            added.push(segment);
        }
        for (id, revision) in revised {
            if let Some(build) = artifacts.get(id).and_then(|k| builds.get_mut(k)) {
                build.revision = *revision;
            }
        }
        let mut segments: Vec<Segment> = self
            .segments
            .iter()
            .filter(|s| s.parts().iter().any(|p| builds.contains_key(&p.build)))
            .cloned()
            .collect();
        segments.extend(added);
        let builds = Arc::new(builds);
        Ok(Self {
            tenant: self.tenant,
            view: Arc::new(view(&builds)?),
            builds,
            artifacts: Arc::new(artifacts),
            segments,
            set: BuildSetId::next(),
        })
    }

    pub fn tenant_id(&self) -> TenantId {
        self.tenant
    }

    /// The chosen builds, one per repository in ascending repository id.
    pub fn builds(&self) -> Vec<BuildPin> {
        self.view.chosen.iter().map(|c| c.pin).collect()
    }

    /// The loaded partition 0s with their assignment revisions.
    pub fn loaded(&self) -> impl Iterator<Item = (ArtifactId, AssignmentRevision)> + '_ {
        (self.artifacts.iter()).map(|(id, key)| (*id, self.builds[key].revision))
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
        self.view.repositories.len()
    }

    /// The name of each repository with a chosen build.
    pub fn catalog(&self) -> BTreeMap<RepositoryId, String> {
        (self.view.repositories.iter())
            .map(|(id, r)| (*id, r.name.clone()))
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
            .filter(|p| self.builds.contains_key(&p.build))
            .count()
    }

    /// The builds `segment` holds, loaded or not.
    pub fn segment_builds(&self, segment: &Segment) -> usize {
        segment.part_count()
    }

    /// What the loaded builds of `segment` declare.
    pub fn live_declared(&self, segment: &Segment) -> u64 {
        (segment.parts().iter())
            .filter_map(|p| self.builds.get(&p.build))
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
        self.builds.contains_key(&part.build)
    }

    /// The index with its segments replaced, keeping builds and view.
    pub(crate) fn with_segments(&self, segments: Vec<Segment>) -> Self {
        Self {
            tenant: self.tenant,
            builds: self.builds.clone(),
            artifacts: self.artifacts.clone(),
            segments,
            set: self.set,
            view: self.view.clone(),
        }
    }
}

/// The view of `builds`: per repository the loaded build with the greatest assignment revision,
/// and among equal revisions the greatest build.
fn view(builds: &BTreeMap<BuildKey, Build>) -> Result<View, DiscoveryError> {
    let mut best: BTreeMap<RepositoryId, (&BuildKey, &Build)> = BTreeMap::new();
    for (key, build) in builds {
        let rank = (build.revision, build.pin.build);
        if best
            .get(&build.pin.repository_id)
            .is_some_and(|(_, b)| (b.revision, b.pin.build) >= rank)
        {
            continue;
        }
        best.insert(build.pin.repository_id, (key, build));
    }
    let mut view = View::default();
    for (repository_id, (key, build)) in best {
        let index = build
            .reader
            .module_index()
            .ok_or(DiscoveryError::Artifact)?;
        view.chosen_of.insert(*key, view.chosen.len());
        view.chosen.push(Chosen {
            pin: build.pin,
            reader: build.reader.clone(),
            base: view.modules,
        });
        view.modules += u64::from(index.module_count());
        for (total, tokens) in view.field_tokens.iter_mut().zip(index.field_tokens()) {
            *total += tokens;
        }
        let name = index.repository_name().to_owned();
        let (namespace, _) = name.rsplit_once('/').unwrap_or(("", &name));
        let repository = Repository {
            namespace: namespace.to_owned(),
            leaf: index.leaf_terms().map(str::to_owned).collect(),
            organization: index.organization_terms().map(str::to_owned).collect(),
            name,
        };
        for term in repository.leaf.iter().chain(&repository.organization) {
            let ids = view.names.entry(term.clone()).or_default();
            if ids.last() != Some(&repository_id) {
                ids.push(repository_id);
            }
        }
        view.repositories.insert(repository_id, repository);
    }
    Ok(view)
}
