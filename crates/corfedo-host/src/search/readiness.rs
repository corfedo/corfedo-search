//! Readiness reports: the state of each assigned placement and the refusal of the newest refused
//! snapshot, read from node state and the serving view, and whether the first loads after the
//! process start have ended. Once the node is loaded, a readiness sample drops the record of those
//! first loads.
use super::assignment::search_entry;
use super::load_error::LoadFailure;
use super::refusal::AssignmentRefusal;
use super::{LoadState, Node, State, Task};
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
    /// loads of the other shards of its build and its tenant's first module index, which is in
    /// service once the tenant's first loads have ended. A load is waited for while it is
    /// pending ([`Task::pending`]).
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
                // The builds with a pending shard load.
                let builds: BTreeSet<BuildPin> = (s.tasks.values())
                    .filter(|task| task.pending())
                    .map(|task| BuildPin::from(task.references[0].content()))
                    .collect();
                // The report lists the assigned entries in order.
                !s.assigned
                    .search
                    .iter()
                    .zip(&report.artifacts)
                    .any(|(p, a)| {
                        a.state == p::PlacementState::Loading as i32
                            && <[u8; 16]>::try_from(a.artifact_id.as_slice())
                                .is_ok_and(|id| initial.contains(&(id, a.assignment_revision)))
                            && search_entry(p).is_some_and(|(a, _)| {
                                !serving.modules.contains_key(&a.content().tenant_id)
                                    || builds.contains(&BuildPin::from(a.content()))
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
            let task = s.tasks.get(&a.id());
            let load = task.and_then(|t| {
                t.failure
                    .map(|f| f.diagnostic(t.state == LoadState::Failed))
            });
            // Until the tenant's first module index is in service its placements are not ready.
            let first = !serving.modules.contains_key(&id);
            let state = if task.is_some_and(Task::failed) {
                p::PlacementState::Failed
            } else if ready && !first {
                p::PlacementState::Ready
            } else {
                p::PlacementState::Loading
            };
            report.artifacts.push(p::ArtifactReadiness {
                artifact_id: a.id().as_uuid().as_bytes().to_vec(),
                assignment_revision: p.assignment_revision,
                state: state as i32,
                diagnostics: load.into_iter().collect(),
            });
        }
        report
    }
}
