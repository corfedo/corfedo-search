//! Each tenant's module index: the one-build segments of its loaded partition 0s, which join it
//! when they are installed and leave it when they are withdrawn, and the merged segments its
//! compactions build ([`super::compaction`]). Requests read a tenant's index once the tenant's
//! first loads have ended ([`super::first_loads`]); every later change is published at once.
use super::{Node, State};
use corfedo_discovery::{Segment, index::DiscoverySnapshot};
use corfedo_model::*;
use corfedo_search::registry::ShardRegistry;
use corfedo_shard::ShardReader;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Splits from a partition 0's load charge its build's module share
/// ([`ShardReader::module_share_bytes`]); none for another partition. The load fails with
/// `load-memory-estimate` when the shard declares less than its reader, its superindex share and
/// its module share.
pub(super) fn split_share(
    reader: &ShardReader,
    memory: &mut MemoryCharge,
) -> Result<Option<MemoryCharge>, MemoryError> {
    if reader.module_index().is_none() {
        return Ok(None);
    }
    let share = reader.module_share_bytes();
    let required = (reader.memory_charge_bytes()? + reader.superindex_bytes())
        .checked_add(share)
        .ok_or(MemoryError::Underestimated)?;
    if required > reader.reference().resident_bytes() {
        return Err(MemoryError::Underestimated);
    }
    memory.split(share, MemoryClass::Modules).map(Some)
}

/// A loaded partition 0's module share: its one-build segment, which reads the build's module
/// index from the shard, and the rest of the share, which its tenant's slack keeps.
pub(super) struct ModuleShare {
    artifact: ArtifactId,
    /// The build's module share: the segment's bytes and the slack.
    declared: u64,
    segment: Segment,
    slack: MemoryCharge,
}

impl ModuleShare {
    /// The share `charge` of the partition 0 `reader`, split into its one-build segment and the
    /// slack.
    pub fn new(reader: Arc<ShardReader>, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        let (artifact, declared) = (reader.reference().id(), charge.bytes());
        let segment = Segment::build(reader, |bytes| {
            charge.split(bytes, MemoryClass::Modules).map(Some)
        })?;
        Ok(Self {
            artifact,
            declared,
            segment,
            slack: charge,
        })
    }
}

/// A tenant's module index and its slack: what its loaded builds declare beyond the bytes of
/// their segments ([`DiscoverySnapshot::slack_bytes`]), which funds the segments its compactions
/// build. Installs add to the slack; withdrawals and compactions shrink it. While the tenant's
/// first loads run, installed partition 0s wait in `pending` and join the index together when
/// they end, so the index is updated once for them rather than once per install.
pub(super) struct Modules {
    pub index: DiscoverySnapshot,
    pub slack: Option<MemoryCharge>,
    pending: Vec<Pending>,
}

/// An installed partition 0 that has not joined its tenant's index.
struct Pending {
    artifact: ArtifactId,
    revision: AssignmentRevision,
    /// What its segment's bytes leave of its module share, which the slack keeps.
    slack: u64,
    segment: Segment,
}

impl Modules {
    fn new(tenant: TenantId) -> Self {
        Self {
            index: DiscoverySnapshot::new(tenant),
            slack: None,
            pending: vec![],
        }
    }

    /// Adds the pending partition 0s to the index.
    fn apply_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let inserted = (self.pending.drain(..))
            .map(|p| (p.revision, p.segment))
            .collect();
        self.index = self
            .index
            .update(&[], &[], inserted)
            .expect("one-build segments of the tenant's partition 0s");
        self.settle();
    }

    /// Shrinks the slack to the index's and the pending partition 0s'.
    pub fn settle(&mut self) {
        let target = self.index.slack_bytes() + self.pending.iter().map(|p| p.slack).sum::<u64>();
        if target == 0 {
            self.slack = None;
        } else if let Some(slack) = &mut self.slack
            && target < slack.bytes()
        {
            slack.shrink(target).expect("a smaller charge");
        }
    }
}

/// The module shares of a tenant's partition 0s that publication installs together.
#[derive(Default)]
pub(super) struct Installing {
    /// Per partition 0 its artifact and module share.
    builds: Vec<(ArtifactId, u64)>,
    segments: Vec<Segment>,
    slack: Vec<MemoryCharge>,
}

impl Installing {
    pub fn push(&mut self, share: ModuleShare) {
        self.builds.push((share.artifact, share.declared));
        self.segments.push(share.segment);
        self.slack.push(share.slack);
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Whether the tenant's index admits the shares: they are charged as its segments and slack
    /// are, to one budget.
    pub fn admitted(&self, s: &State, tenant: TenantId) -> bool {
        s.modules.get(&tenant).is_some_and(|m| {
            let segments: Vec<&Segment> = self.segments.iter().collect();
            m.index.admits(&segments, &self.slack, m.slack.as_ref())
        })
    }
}

/// Adds installed partition 0s, in `installing`'s order with their assignment revisions
/// (`None` for one that publication did not install), to the tenant's index, or to its pending
/// ones while its first loads run; the shares of the others are released.
pub(super) fn installed(
    s: &mut State,
    tenant: TenantId,
    installing: Installing,
    revisions: Vec<Option<AssignmentRevision>>,
) {
    let deferred = s.first_loads.running(tenant);
    let Some(m) = s.modules.get_mut(&tenant) else {
        return;
    };
    let Installing {
        builds,
        segments,
        slack,
    } = installing;
    for ((((artifact, declared), segment), slack), revision) in
        builds.into_iter().zip(segments).zip(slack).zip(revisions)
    {
        let Some(revision) = revision else {
            continue;
        };
        // A reloaded partition 0's earlier pending segment goes.
        m.pending.retain(|p| p.artifact != artifact);
        m.pending.push(Pending {
            artifact,
            revision,
            slack: declared - segment.memory_charge_bytes(),
            segment,
        });
        match &mut m.slack {
            Some(tenant_slack) => tenant_slack.absorb(slack).expect("one managed budget"),
            None => m.slack = Some(slack),
        }
    }
    if !deferred {
        m.apply_pending();
    }
    // A reloaded partition 0's earlier segment and its slack go.
    m.settle();
}

/// After a set is applied: keeps the indexes of the tenants with search placements, starting
/// empty ones for new tenants, and removes from each the partition 0s that are no longer loaded
/// and takes the assignment revisions of the others.
pub(super) fn reconcile(s: &mut State, registry: &ShardRegistry) {
    let tenants: BTreeSet<TenantId> = s
        .tasks
        .values()
        .flat_map(|t| t.references.iter().map(|a| a.content().tenant_id))
        .collect();
    s.modules.retain(|tenant, _| tenants.contains(tenant));
    for tenant in tenants {
        let m = s
            .modules
            .entry(tenant)
            .or_insert_with(|| Modules::new(tenant));
        let snapshot = registry.snapshot(tenant);
        let current = |id: ArtifactId| {
            snapshot
                .desired()
                .get(&id)
                .filter(|_| snapshot.loaded_shard(id).is_some())
                .map(|p| p.assignment_revision)
        };
        let pending = m.pending.len();
        m.pending.retain_mut(|p| match current(p.artifact) {
            Some(revision) => {
                p.revision = revision;
                true
            }
            None => false,
        });
        if m.pending.len() < pending {
            m.settle();
        }
        let mut removed = vec![];
        let mut revised = vec![];
        for (id, revision) in m.index.loaded() {
            match snapshot
                .desired()
                .get(&id)
                .filter(|_| snapshot.loaded_shard(id).is_some())
            {
                None => removed.push(id),
                Some(p) if p.assignment_revision != revision => {
                    revised.push((id, p.assignment_revision))
                }
                Some(_) => {}
            }
        }
        if removed.is_empty() && revised.is_empty() {
            continue;
        }
        m.index = m
            .index
            .update(&removed, &revised, vec![])
            .expect("an update without new segments");
        m.settle();
    }
}

impl Node {
    /// Ends the first loads that ended and publishes the module index of every tenant whose
    /// first loads have ended, when they differ from the ones in service; the caller holds the
    /// node state lock. A tenant whose first loads end is compacted at once.
    pub(super) fn publish_modules(&self, s: &mut State) {
        let State {
            tasks,
            first_loads,
            modules,
            ..
        } = s;
        if first_loads.prune(tasks) {
            self.compaction.notify_one();
        }
        for (_, m) in modules
            .iter_mut()
            .filter(|(tenant, _)| !first_loads.running(**tenant))
        {
            m.apply_pending();
        }
        let next: BTreeMap<TenantId, DiscoverySnapshot> = (modules.iter())
            .filter(|(tenant, _)| !first_loads.running(**tenant))
            .map(|(tenant, m)| (*tenant, m.index.clone()))
            .collect();
        let current = &self.serving().modules;
        let unchanged = next.len() == current.len()
            && next.iter().zip(current).all(|((t, a), (u, b))| {
                t == u
                    && a.build_set() == b.build_set()
                    && a.segments().len() == b.segments().len()
                    && a.segments()
                        .iter()
                        .zip(b.segments())
                        .all(|(x, y)| x.id() == y.id())
            });
        if !unchanged {
            self.publish_serving(s, |v| v.modules = next);
            self.changed();
        }
    }
}
