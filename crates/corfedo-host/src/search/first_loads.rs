//! Each tenant's first loads: the shard loads of the first assignment snapshot that places the
//! tenant on the node. The module index waits for them before its first rebuild, and compaction
//! merges nothing of the tenant until they end.
use super::{Key, Task};
use corfedo_model::{ArtifactId, TenantId};
use std::collections::{BTreeMap, BTreeSet};

/// The tenants with search placements and, per tenant, its first loads that have not ended;
/// none once they all have.
#[derive(Default)]
pub(super) struct FirstLoads(BTreeMap<TenantId, BTreeSet<ArtifactId>>);

impl FirstLoads {
    /// After a set is applied: forgets the tenants it no longer places and starts tracking the
    /// new ones with their shard loads of this set.
    pub fn reconcile(&mut self, tasks: &BTreeMap<Key, Task>) {
        let mut loads: BTreeMap<TenantId, BTreeSet<ArtifactId>> = BTreeMap::new();
        for (key, task) in tasks {
            match key {
                Key::Shard(id) => {
                    loads
                        .entry(task.references[0].content().tenant_id)
                        .or_default()
                        .insert(*id);
                }
                Key::Modules(tenant) => {
                    loads.entry(*tenant).or_default();
                }
            }
        }
        self.0.retain(|tenant, _| loads.contains_key(tenant));
        for (tenant, ids) in loads {
            self.0.entry(tenant).or_insert(ids);
        }
    }

    /// Forgets the loads that ended; returns whether some tenant's last first load ended.
    pub fn prune(&mut self, tasks: &BTreeMap<Key, Task>) -> bool {
        let mut ended = false;
        for loads in self.0.values_mut().filter(|loads| !loads.is_empty()) {
            loads.retain(|id| tasks.get(&Key::Shard(*id)).is_some_and(Task::pending));
            ended |= loads.is_empty();
        }
        ended
    }

    /// Whether the tenant's first loads run.
    pub fn running(&self, tenant: TenantId) -> bool {
        self.0.get(&tenant).is_some_and(|loads| !loads.is_empty())
    }
}
