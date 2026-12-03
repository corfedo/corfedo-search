//! Assignment snapshots: validation against the node's durable placement authority, the
//! authority record written before a snapshot applies, and the snapshot's load tasks and
//! desired sets, staged against the serving registry and committed in one step under the node
//! state lock. A refused snapshot keeps the
//! accepted assignment and the serving view and replaces the recorded refusal, which readiness
//! reports until a later snapshot is accepted.
use super::authority::{AUTHORITY_RECORD, Authority};
use super::load_error::LoadFailure;
use super::refusal::AssignmentRefusal;
use super::{Key, LoadState, Node, Serving, State, Task, modules};
use anyhow::{Result, ensure};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::durable;
use corfedo_search::registry::{Placement, StagedDesired};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

/// A validated snapshot's authority and serving state, applied only after its authority is durable.
struct PreparedSnapshot {
    authority: Authority,
    tasks: BTreeMap<Key, Task>,
    /// The tenants' desired sets, staged against the serving registry.
    desired: StagedDesired,
    wanted: BTreeSet<ArtifactId>,
    /// The identities the record keeps only in the snapshot.
    recorded: BTreeSet<ArtifactId>,
}

impl Node {
    /// Reconciliation and publication are serialized off the async reactor.
    pub async fn reconcile(self: &Arc<Self>, snapshot: p::AssignmentSnapshot) -> Result<()> {
        let _permit = self
            .control_lane
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow::anyhow!("reconciliation busy"))?;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = _permit;
            this.apply(snapshot)
        })
        .await??;
        self.notify.notify_one();
        self.changed();
        Ok(())
    }

    /// Records a set that broke the placement rule or the order of its parts. The node keeps
    /// serving its authority and reports the refusal until it accepts a later set.
    pub(crate) fn refuse_invalid(&self, revision: u64) {
        let mut s = self.state.lock().expect("node state");
        tracing::warn!(name: "corfedo_assignment_refused", revision,
            authority_revision = s.assigned.snapshot_revision,
            code = AssignmentRefusal::Invalid.code(), error = "invalid assignment parts",
            "assignment snapshot refused; serving the previous assignment");
        s.refusal = Some((revision, AssignmentRefusal::Invalid));
        drop(s);
        self.changed();
    }

    fn apply(&self, mut incoming: p::AssignmentSnapshot) -> Result<()> {
        let node: NodeIdentity = incoming
            .node
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("node identity"))?
            .try_into()?;
        ensure!(node == self.identity, "node incarnation fenced");
        incoming.node = None;
        incoming.search.sort_by(|a, b| {
            fn id(p: &p::SearchPlacement) -> Option<&[u8]> {
                p.artifact.as_ref().map(|a| a.artifact_id.as_slice())
            }
            id(a).cmp(&id(b))
        });
        let mut s = self.state.lock().expect("node state");
        let serving = self.serving();
        ensure!(!serving.shutdown, "node shutting down");
        tracing::debug!(name: "corfedo_reconcile_prepare", revision = incoming.snapshot_revision, "preparing assignment publication");
        if serving.confirmed && incoming == s.assigned {
            return Ok(());
        }
        // A refused snapshot changes nothing: the node keeps serving its authority and reports the refusal.
        let prepared = self.prepare(&s, &serving, &incoming).and_then(|prepared| {
            let record = prepared.authority.record(&incoming, &prepared.recorded)?;
            Ok((prepared, record))
        });
        let (
            PreparedSnapshot {
                authority,
                tasks,
                desired,
                wanted,
                ..
            },
            record,
        ) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let refusal = AssignmentRefusal::classify(&error);
                tracing::warn!(name: "corfedo_assignment_refused", revision = incoming.snapshot_revision,
                    authority_revision = s.assigned.snapshot_revision, code = refusal.code(), error = format!("{error:#}"),
                    "assignment snapshot refused; serving the previous assignment");
                s.refusal = Some((incoming.snapshot_revision, refusal));
                return Ok(());
            }
        };
        let now = tokio::time::Instant::now();
        durable::write_record(&self.config.common.data_dir.join(AUTHORITY_RECORD), &record)?;
        for t in s.tasks.values() {
            if !tasks
                .get(&t.key)
                .is_some_and(|next| next.revision == t.revision)
            {
                t.cancel.cancel();
            }
        }
        s.authority = authority;
        s.refusal = None;
        s.tasks = tasks;
        // The registry's writers all run under the node state lock: this commit, installs
        // (`scheduler`) and compaction commits (`compaction`). The staged snapshots are so still
        // current and the commit applies them.
        serving
            .search
            .registry()
            .commit_desired(desired)
            .expect("desired sets staged under the node state lock");
        modules::reconcile(&mut s, serving.search.registry());
        let State {
            tasks, first_loads, ..
        } = &mut *s;
        first_loads.reconcile(tasks);
        self.publish_serving(&s, |v| {
            v.confirmed = true;
            v.modules.retain(|tenant, _| s.modules.contains_key(tenant));
        });
        let cached: Vec<_> = s.cache.keys().copied().collect();
        for id in cached {
            if wanted.contains(&id) {
                s.evictions.remove(&id);
            } else {
                s.evictions.entry(id).or_insert((
                    incoming.snapshot_revision,
                    now + Duration::from_millis(self.config.eviction_grace_ms.into()),
                ));
            }
        }
        // The first snapshot accepted since the process start. An entry without an artifact ID is
        // malformed and never loads.
        if !serving.confirmed {
            s.initial = Some(
                incoming
                    .search
                    .iter()
                    .filter_map(|p| {
                        let id = p.artifact.as_ref()?.artifact_id.as_slice();
                        Some((id.try_into().ok()?, p.assignment_revision))
                    })
                    .collect(),
            );
        }
        s.assigned = incoming;
        Ok(())
    }

    /// Validates a snapshot against the node's authority and builds its state without changing the node.
    fn prepare(
        &self,
        s: &State,
        serving: &Serving,
        incoming: &p::AssignmentSnapshot,
    ) -> Result<PreparedSnapshot> {
        // The snapshot as a whole: well formed, not older than the accepted one, and within
        // capacity.
        let previous = &s.assigned;
        ensure!(
            corfedo_protocol::parts::entries_fit(&incoming.search),
            AssignmentRefusal::Invalid
        );
        PlacementSnapshotRevision::new(incoming.snapshot_revision)?;
        ensure!(
            incoming.snapshot_revision >= previous.snapshot_revision,
            AssignmentRefusal::Stale
        );
        ensure!(
            incoming.snapshot_revision != previous.snapshot_revision || incoming == previous,
            AssignmentRefusal::Stale
        );
        ensure!(
            incoming.search.len() <= self.config.max_assignments,
            AssignmentRefusal::AssignmentCapacity
        );

        let mut authority = s.authority.clone();
        let mut tasks = BTreeMap::new();
        let mut wanted = BTreeSet::new();
        let now = tokio::time::Instant::now();
        let task = |key: Key, references: Vec<ArtifactReference>| Task {
            key,
            revision: incoming.snapshot_revision,
            references,
            cancel: WorkCancellation::default(),
            transfer: 0,
            download: 0,
            attempts: 0,
            state: LoadState::Queued,
            failure: None,
            modules: None,
            retry_at: now,
        };
        // An entry refused alone is not loaded; readiness reports it failed with the refusal.
        let refused = |mut task: Task, refusal: AssignmentRefusal| {
            task.state = LoadState::Failed;
            task.failure = Some(LoadFailure::Refused(refusal));
            task
        };
        // A kept entry keeps its load, unless the entry was refused before.
        let kept_task = |key: &Key| {
            s.tasks
                .get(key)
                .filter(|t| !matches!(t.failure, Some(LoadFailure::Refused(_))))
                .cloned()
        };

        // Each build's content, partition count, placed partitions and first refusal; a build
        // loads only when all its partitions are placed and none is refused.
        let mut builds: BTreeMap<
            BuildPin,
            (
                ContentIdentity,
                u32,
                BTreeSet<u32>,
                Option<AssignmentRefusal>,
            ),
        > = BTreeMap::new();
        let mut placements: BTreeMap<BuildPin, Vec<Placement>> = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut placed = BTreeSet::new();
        // Both placement lists are sorted by artifact ID, so one forward walk finds each kept placement.
        let mut kept = previous.search.iter().peekable();

        // Check each placement and give it a load task.
        for p in &incoming.search {
            let id = p.artifact.as_ref().map(|a| a.artifact_id.as_slice());
            while kept
                .next_if(|k| k.artifact.as_ref().map(|a| a.artifact_id.as_slice()) < id)
                .is_some()
            {}
            let identical = kept.peek().is_some_and(|k| *k == p);
            // A malformed entry has no load; readiness reports it from the entry.
            let Some((a, revision)) = search_entry(p) else {
                continue;
            };

            placed.insert(a.content().tenant_id);
            // A placement kept from the accepted snapshot stays valid. Control writes any other
            // placement's assignment revision as the snapshot revision it bumps the node to, so
            // it is newer than the accepted snapshot and at most this one.
            ensure!(
                identical
                    || (previous.snapshot_revision < p.assignment_revision
                        && p.assignment_revision <= incoming.snapshot_revision),
                AssignmentRefusal::Stale
            );
            ensure!(seen.insert(a.id()), "duplicate artifact");

            let pin = BuildPin::from(a.content());
            let part = a.partition().expect("shard partition");
            let build = builds
                .entry(pin)
                .or_insert_with(|| (a.content().clone(), part.count(), BTreeSet::new(), None));
            ensure!(
                build.0 == *a.content()
                    && build.1 == part.count()
                    && build.2.insert(part.ordinal()),
                AssignmentRefusal::Invalid
            );

            let key = Key::Shard(a.id());
            if let Err(refusal) = self.check_reference(&authority.known, &a) {
                build.3.get_or_insert(refusal);
                tasks.insert(key.clone(), refused(task(key, vec![a]), refusal));
                continue;
            }
            authority.known.insert(a.id(), a.clone());
            let loading = identical.then(|| kept_task(&key)).flatten();
            tasks.insert(
                key.clone(),
                loading.unwrap_or_else(|| task(key, vec![a.clone()])),
            );
            placements.entry(pin).or_default().push(Placement {
                artifact: a,
                assignment_revision: revision,
            });
        }

        // Only complete builds without a refused partition are wanted.
        let mut tenants: BTreeMap<TenantId, Vec<Placement>> = BTreeMap::new();
        for (pin, (content, count, parts, refusal)) in builds {
            let placements = placements.remove(&pin).unwrap_or_default();
            if refusal.is_none() && parts.len() == count as usize {
                wanted.extend(placements.iter().map(|p| p.artifact.id()));
                tenants
                    .entry(content.tenant_id)
                    .or_default()
                    .extend(placements);
                continue;
            }
            // The other partitions of a build with a missing or refused partition are refused
            // with it.
            for p in placements {
                let key = Key::Shard(p.artifact.id());
                let refusal = refusal.unwrap_or(AssignmentRefusal::Invalid);
                tasks.insert(key.clone(), refused(task(key, vec![p.artifact]), refusal));
            }
        }

        // Each tenant with search placements has one module index task, kept across sets.
        for tenant in placed {
            let key = Key::Modules(tenant);
            let kept = s.tasks.get(&key).cloned();
            tasks.insert(key.clone(), kept.unwrap_or_else(|| task(key, vec![])));
        }

        // Stage each tenant's desired placements against the serving registry; a shard already
        // loaded there is installed.
        let mut registry = serving.search.registry().stage_desired();
        // Removed tenants also need an empty desired set in the new view.
        for (a, _) in previous.search.iter().filter_map(search_entry) {
            tenants.entry(a.content().tenant_id).or_default();
        }
        for (tenant, placements) in tenants {
            let tokens = registry.set_desired(
                tenant,
                PlacementSnapshotRevision::new(incoming.snapshot_revision)?,
                placements,
            )?;
            let snapshot = registry.snapshot(tenant);
            for token in tokens {
                if snapshot.loaded_shard(token.artifact.id()).is_some() {
                    tasks
                        .get_mut(&Key::Shard(token.artifact.id()))
                        .expect("task")
                        .state = LoadState::Installed;
                }
            }
        }

        // An identity stays while the node holds its artifact: assigned, cached, awaiting deletion or still
        // loading. A later reference with a forgotten identity is downloaded and verified again.
        let held: BTreeSet<ArtifactId> = wanted
            .iter()
            .copied()
            .chain(s.cache.keys().copied())
            .chain(s.retired_cache.values().map(|r| r.reference.id()))
            .chain(
                s.tasks
                    .values()
                    .flat_map(|t| t.references.iter().map(|a| a.id())),
            )
            .collect();
        authority.known.retain(|id, _| held.contains(id));

        // A restart reads held identities before the snapshot's entries. An identity that a
        // refused entry names with other content is also recorded as held, so the refused entry
        // cannot take it whatever their order.
        let conflicted: BTreeSet<ArtifactId> = tasks
            .values()
            .filter(|t| matches!(t.failure, Some(LoadFailure::Refused(_))))
            .flat_map(|t| &t.references)
            .filter(|a| {
                authority
                    .known
                    .get(&a.id())
                    .is_some_and(|known| known != *a)
            })
            .map(|a| a.id())
            .collect();
        let recorded = wanted.difference(&conflicted).copied().collect();

        Ok(PreparedSnapshot {
            authority,
            tasks,
            desired: registry,
            wanted,
            recorded,
        })
    }

    /// Why the node cannot load `a`: its format or size, its storage backend, or another
    /// reference under its identity.
    fn check_reference(
        &self,
        known: &BTreeMap<ArtifactId, ArtifactReference>,
        a: &ArtifactReference,
    ) -> Result<(), AssignmentRefusal> {
        if a.format().get() != corfedo_shard::FORMAT_VERSION
            || a.size_bytes() > self.max_artifact_bytes()
        {
            return Err(AssignmentRefusal::ArtifactLimits);
        }
        if !self.stores.contains_key(a.location().backend()) {
            return Err(AssignmentRefusal::StorageBackend);
        }
        if known.get(&a.id()).is_some_and(|known| known != a) {
            return Err(AssignmentRefusal::Invalid);
        }
        Ok(())
    }
}

/// A search entry's shard reference and assignment revision, or none when it is malformed.
pub(super) fn search_entry(
    p: &p::SearchPlacement,
) -> Option<(ArtifactReference, AssignmentRevision)> {
    let a: ArtifactReference = p.artifact.as_ref()?.try_into().ok()?;
    let revision = AssignmentRevision::new(p.assignment_revision).ok()?;
    (a.kind() == ArtifactKind::Shard && a.partition().is_some()).then_some((a, revision))
}
