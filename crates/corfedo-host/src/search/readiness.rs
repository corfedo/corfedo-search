//! Readiness reports: the state of each assigned placement and the refusal of the newest refused
//! snapshot, read from node state and the serving view, and whether the first loads after the
//! process start have ended. Once the node is loaded, a readiness sample drops the record of those
//! first loads.
use super::assignment::search_entry;
use super::load_error::LoadFailure;
use super::refusal::AssignmentRefusal;
use super::{Key, LoadState, Node, State, Task};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use std::{collections::BTreeSet, sync::Arc};

impl Node {
    pub fn readiness(&self) -> p::ReportReadinessRequest {
        self.readiness_from(&self.state.lock().expect("node state"))
    }

    /// The current readiness, and whether in it the first loads have ended: the node accepted a
    /// snapshot since the process start and none of that snapshot's placements waits for a
    /// pending load. A placement whose own load failed, or that a later snapshot withdrew or
    /// assigned again, has ended. A placement that reports loading waits for its own load, the
    /// loads of the other shards of its build and its tenant's first module index; one that
    /// reports the failure of its tenant's first module index waits for that index. A load or a
    /// rebuild is waited for while it is pending ([`Task::pending`]).
    pub(crate) fn readiness_sample(&self) -> (p::ReportReadinessRequest, bool) {
        let mut s = self.state.lock().expect("node state");
        if self.readiness.loaded() {
            s.initial = None;
        }
        let report = self.readiness_from(&s);
        let serving = self.serving();
        // A node that is shutting down reports no placements.
        let ended = !serving.shutdown
            && s.initial.as_ref().is_some_and(|initial| {
                // The builds with a pending shard load and the tenants with a pending first
                // module index.
                let mut builds = BTreeSet::new();
                let mut tenants = BTreeSet::new();
                for task in s.tasks.values().filter(|task| task.pending()) {
                    match task.key {
                        Key::Shard(_) => {
                            builds.insert(BuildPin::from(task.references[0].content()));
                        }
                        Key::Modules(tenant) if !serving.modules.contains_key(&tenant) => {
                            tenants.insert(tenant);
                        }
                        Key::Modules(_) => {}
                    }
                }
                // The report lists the assigned entries in order.
                !s.assigned
                    .search
                    .iter()
                    .zip(&report.artifacts)
                    .any(|(p, a)| {
                        let loading = a.state == p::PlacementState::Loading as i32;
                        (loading || a.state == p::PlacementState::Failed as i32)
                            && <[u8; 16]>::try_from(a.artifact_id.as_slice())
                                .is_ok_and(|id| initial.contains(&(id, a.assignment_revision)))
                            && search_entry(p).is_some_and(|(a, _)| {
                                let modules = tenants.contains(&a.content().tenant_id);
                                if loading {
                                    modules || builds.contains(&BuildPin::from(a.content()))
                                } else {
                                    // A failed placement whose own load did not fail reports the
                                    // failure of its tenant's module index rebuild.
                                    modules
                                        && !s
                                            .tasks
                                            .get(&Key::Shard(a.id()))
                                            .is_some_and(Task::failed)
                                }
                            })
                    })
            });
        (report, ended)
    }

    /// The current readiness, or none while another operation holds node state.
    pub(crate) fn try_readiness(&self) -> Option<p::ReportReadinessRequest> {
        self.state.try_lock().ok().map(|s| self.readiness_from(&s))
    }

    fn readiness_from(&self, s: &State) -> p::ReportReadinessRequest {
        let snapshot = &s.assigned;
        let serving = self.serving();
        let mut report = p::ReportReadinessRequest {
            node: Some((&self.identity).into()),
            snapshot_revision: snapshot.snapshot_revision,
            refusal: s
                .refusal
                .map(|(revision, refusal)| refusal.report(revision)),
            ..Default::default()
        };
        if !serving.confirmed || serving.shutdown {
            return report;
        }
        let mut tenant: Option<(TenantId, Arc<corfedo_search::registry::SearchSnapshot>)> = None;
        let malformed = || vec![LoadFailure::Refused(AssignmentRefusal::Invalid).diagnostic(true)];
        for p in &snapshot.search {
            let Some((a, _)) = search_entry(p) else {
                report.artifacts.push(p::ArtifactReadiness {
                    artifact_id: p
                        .artifact
                        .as_ref()
                        .map(|a| a.artifact_id.clone())
                        .unwrap_or_default(),
                    assignment_revision: p.assignment_revision,
                    state: p::PlacementState::Failed as i32,
                    diagnostics: malformed(),
                });
                continue;
            };
            let id = a.content().tenant_id;
            if tenant.as_ref().is_none_or(|(t, _)| *t != id) {
                tenant = Some((id, serving.search.registry().snapshot(id)));
            }
            let ready = tenant
                .as_ref()
                .expect("tenant snapshot")
                .1
                .active_build(&BuildPin::from(a.content()))
                .is_some();
            let task = s.tasks.get(&Key::Shard(a.id()));
            let load = task.and_then(|t| {
                t.failure
                    .map(|f| f.diagnostic(t.state == LoadState::Failed))
            });
            let modules = s.modules.get(&id);
            // Until the tenant's first module index is in service its placements are not ready,
            // and its partition 0s report the rebuild's failure, FAILED once it failed or was
            // refused, until a rebuild succeeds.
            let first = modules.filter(|_| !serving.modules.contains_key(&id));
            let rebuild = first
                .filter(|_| a.partition().is_some_and(|p| p.ordinal() == 0))
                .and_then(|m| {
                    let t = s.tasks.get(&Key::Modules(id))?;
                    let exhausted = t.state == LoadState::Failed;
                    m.first_failure
                        .map(|f| (true, f.diagnostic(exhausted)))
                        .or_else(|| t.failure.map(|f| (false, f.diagnostic(exhausted))))
                });
            // While a rebuild is refused for memory capacity, the loaded partition 0s whose build
            // the index in service does not hold report the refusal.
            let refused = modules
                .filter(|m| {
                    m.refused
                        && a.partition().is_some_and(|p| p.ordinal() == 0)
                        && tenant
                            .as_ref()
                            .is_some_and(|(_, t)| t.loaded_shard(a.id()).is_some())
                        // The index's builds are in repository-id order, one per repository.
                        && serving.modules.get(&id).is_some_and(|index| {
                            index
                                .snapshot()
                                .builds()
                                .binary_search(&BuildPin::from(a.content()))
                                .is_err()
                        })
                })
                .map(|_| (true, LoadFailure::MemoryCapacity.diagnostic(false)));
            let rebuild = rebuild.or(refused);
            let excluded = modules.and_then(|m| m.excluded.get(&a.id()));
            let (state, diagnostic) = match (excluded, rebuild) {
                (Some(f), _) => (p::PlacementState::Failed, Some(f.diagnostic(true))),
                _ if task.is_some_and(Task::failed) => (p::PlacementState::Failed, load),
                (_, Some((true, d))) => (p::PlacementState::Failed, Some(d)),
                _ if ready && first.is_none() => (p::PlacementState::Ready, load),
                (_, rebuild) => (p::PlacementState::Loading, load.or(rebuild.map(|(_, d)| d))),
            };
            report.artifacts.push(p::ArtifactReadiness {
                artifact_id: a.id().as_uuid().as_bytes().to_vec(),
                assignment_revision: p.assignment_revision,
                state: state as i32,
                diagnostics: diagnostic.into_iter().collect(),
            });
        }
        report
    }
}
