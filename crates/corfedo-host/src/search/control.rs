use super::Node;
use anyhow::{Result, ensure};
use corfedo_protocol::engine as p;
use corfedo_protocol::parts::{MAX_PARTS, PART_BYTES, entries_fit};
use corfedo_runtime::{Platform, Reconnect, interval, reconnectable};
use prost::Message;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Runs the node's control session and its load scheduler until `stop` is cancelled or one of them fails.
///
/// The node then stops in this order: the control session ends; the node tells Control of the stop; `closed`
/// completes, in which the caller stops accepting requests and waits for the running ones; loads stop, which ends
/// serving; compute admission, the ranking lane and the search workers stop.
pub async fn run(
    node: Arc<Node>,
    platform: Platform,
    stop: CancellationToken,
    closed: impl Future<Output = ()>,
) -> Result<()> {
    let scheduler_stop = CancellationToken::new();
    let mut scheduler = tokio::spawn(node.clone().run_scheduler(scheduler_stop.clone()));
    let mut controller = tokio::spawn(control(node.clone(), platform.clone(), stop.clone()));
    let (controlled, scheduled) = tokio::select! {
        controlled = &mut controller => (controlled, None),
        scheduled = &mut scheduler => {
            stop.cancel();
            (controller.await, Some(scheduled))
        }
    };
    announce_stop(&node, &platform).await;
    closed.await;
    // The scheduler's end marks the serving view as shut down, so it follows the last request.
    let scheduled = match scheduled {
        Some(scheduled) => scheduled,
        None => {
            scheduler_stop.cancel();
            scheduler.await
        }
    };
    node.drain().await;
    match scheduled {
        Ok(Ok(())) => controlled?,
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e.into()),
    }
}

/// Tells Control that the node's process stops, within the request timeout. Control then stops routing to the node;
/// after a failed, unfinished or refused call it learns of the stop from the missing heartbeats. The stop continues
/// either way.
async fn announce_stop(node: &Node, platform: &Platform) {
    let request = p::StopNodeRequest {
        node: Some((&node.identity).into()),
    };
    let mut lifecycle = platform.lifecycle();
    // The request's own timeout ends with the response headers; this one also bounds the answer that follows them.
    let answered = tokio::time::timeout(
        platform.timeout,
        lifecycle.stop_node(platform.request(request)),
    )
    .await
    .unwrap_or_else(|_| {
        Err(tonic::Status::deadline_exceeded(
            "the answer did not complete within the request timeout",
        ))
    });
    match answered.map(|r| r.into_inner().decision) {
        Ok(decision) if decision == p::LifecycleDecision::Accepted as i32 => {
            tracing::info!(name: "corfedo_stop_announced", "control accepted the node's stop")
        }
        Ok(decision) => {
            tracing::warn!(name: "corfedo_stop_refused", decision = ?p::LifecycleDecision::try_from(decision),
                "control refused the node's stop")
        }
        Err(e) => {
            tracing::warn!(name: "corfedo_stop_unannounced", code = ?e.code(), error = %e,
                "control was not told of the node's stop")
        }
    }
}

async fn control(node: Arc<Node>, platform: Platform, stop: CancellationToken) -> Result<()> {
    let identity = Some((&node.identity).into());
    let mut sequence = 0;
    // Whether the next session sends its first heartbeat at once: not after a session without an accepted heartbeat.
    let mut prompt = true;
    let mut reconnect = Reconnect::new(interval(node.config.common.retry_ms)?);
    loop {
        if stop.is_cancelled() {
            break;
        }
        let request = p::RegisterNodeRequest {
            node: identity.clone(),
            role: p::NodeRole::Search as i32,
            engine_release: corfedo_runtime::compatibility::ENGINE_RELEASE.into(),
            supported_protocol_versions: corfedo_protocol::SEARCH_PROTOCOL_VERSIONS.to_vec(),
            advertised_endpoint: node.config.advertised_endpoint.clone(),
            supported_artifact_formats: corfedo_runtime::compatibility::artifact_formats(),
            storage_backends: node.storage_backends(),
            capacity: Some(p::register_node_request::Capacity::Search(node.capacity())),
            zone: node.config.common.zone.clone().unwrap_or_default(),
        };
        let registered = platform
            .lifecycle()
            .register_node(platform.request(request))
            .await;
        let ack = match registered {
            Ok(r) => r.into_inner(),
            Err(e) if reconnectable(&e) => {
                let wait = reconnect.next_wait();
                tracing::warn!(name: "corfedo_control_unavailable", code = ?e.code(), error = %e,
                    retry_ms = wait.as_millis() as u64, "control registration failed; retrying");
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(wait) => {}
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if reconnect.reset() {
            tracing::info!(name: "corfedo_control_recovered", "registered with control after a retry");
        }
        corfedo_runtime::compatibility::validate_acceptance(&ack, p::NodeRole::Search)?;
        let heartbeat = interval(ack.heartbeat_interval_ms)?;
        node.readiness.set_registered(true);
        let ended = session(
            node.clone(),
            platform.clone(),
            stop.clone(),
            heartbeat,
            &mut sequence,
            &mut prompt,
        )
        .await;
        node.readiness.set_registered(false);
        ended?;
    }
    Ok(())
}

/// One registered session: the assignment watch, reconciliation, readiness reports and serial heartbeats, until
/// `stop`, a failure, or a heartbeat that fails or that Control answers with `Reregister`.
///
/// The first heartbeat follows the accepted registration at once: Control routes to the node only while its last
/// heartbeat is recent, and the registration of an incarnation it already knows does not count as a heartbeat. When
/// the session before got no heartbeat accepted (`prompt` is unset), the first heartbeat waits one interval instead,
/// so a Control that accepts registrations and fails heartbeats is asked once per interval.
async fn session(
    node: Arc<Node>,
    platform: Platform,
    stop: CancellationToken,
    mut heartbeat: Duration,
    sequence: &mut u64,
    prompt: &mut bool,
) -> Result<()> {
    let session_stop = stop.child_token();
    let reporter = Arc::new(Reporter::default());
    let (send, receive) = tokio::sync::mpsc::channel(1);
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(watch(
        node.clone(),
        platform.clone(),
        send,
        session_stop.clone(),
    ));
    tasks.spawn(apply(node.clone(), receive, session_stop.clone()));
    tasks.spawn(report(
        node.clone(),
        platform.clone(),
        reporter.clone(),
        session_stop.clone(),
    ));
    let mut next = tokio::time::Instant::now();
    if !std::mem::take(prompt) {
        next += heartbeat;
    }
    let outcome: Result<()> = async {
        loop {
            tokio::select! {
                // A requested stop comes before a heartbeat that is due at the same time.
                biased;
                _ = stop.cancelled() => break,
                done = tasks.join_next() => {
                    done.expect("control tasks")??;
                    break;
                }
                _ = tokio::time::sleep_until(next) => {
                    *sequence += 1;
                    let readiness_generation = reporter.attest(node.try_readiness());
                    let response = platform
                        .lifecycle()
                        .heartbeat(platform.request(p::HeartbeatRequest {
                            node: Some((&node.identity).into()),
                            sequence: *sequence,
                            indexer: None,
                            readiness_generation,
                        }))
                        .await;
                    let ack = match response {
                        Ok(r) => r.into_inner(),
                        Err(e) if reconnectable(&e) => {
                            tracing::warn!(
                                name: "corfedo_control_lost",
                                code = ?e.code(),
                                error = %e,
                                "control heartbeat failed; registering again"
                            );
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    if ack.decision == p::LifecycleDecision::Reregister as i32 {
                        break;
                    }
                    ensure!(
                        ack.decision == p::LifecycleDecision::Accepted as i32,
                        "node heartbeat fenced"
                    );
                    *prompt = true;
                    heartbeat = interval(ack.heartbeat_interval_ms)?;
                    next = tokio::time::Instant::now() + heartbeat;
                }
            }
        }
        Ok(())
    }
    .await;
    session_stop.cancel();
    let mut outcome = outcome;
    // Reconciliation and report sampling may own blocking work; join it before reregistering.
    while let Some(joined) = tasks.join_next().await {
        let result = joined.map_err(anyhow::Error::from).and_then(|r| r);
        if outcome.is_ok() {
            outcome = result;
        }
    }
    outcome
}

async fn watch(
    node: Arc<Node>,
    platform: Platform,
    send: tokio::sync::mpsc::Sender<Assembled>,
    stop: CancellationToken,
) -> Result<()> {
    let retry = interval(node.config.common.retry_ms)?;
    // A rebuilt platform channel carries the node's new certificate; the watch moves to it at once.
    let mut channels = platform.channel_changes();
    loop {
        channels.mark_unchanged();
        let mut reopen = false;
        let mut client = platform.fleet();
        let connect =
            client.watch_assignments(platform.stream_request(p::WatchAssignmentsRequest {
                node: Some((&node.identity).into()),
            }));
        let connected = tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            result = tokio::time::timeout(platform.timeout, connect) => result,
        };
        match connected {
            Ok(Ok(response)) => {
                let mut stream = response.into_inner();
                // A reconnected stream starts with part 0 of the current set.
                let mut assembly = Assembly::default();
                loop {
                    let received = tokio::select! {
                        _ = stop.cancelled() => return Ok(()),
                        _ = channels.changed() => { reopen = true; break; }
                        received = stream.message() => received,
                    };
                    match received {
                        Ok(Some(part)) => match assembly.add(part) {
                            Assembled::Pending => {}
                            assembled => tokio::select! {
                                _ = stop.cancelled() => return Ok(()),
                                result = send.send(assembled) => { result?; },
                            },
                        },
                        Ok(None) => break,
                        Err(e) if reconnectable(&e) => {
                            tracing::warn!(name: "corfedo_assignment_watch_lost", code = ?e.code(), error = %e,
                                "assignment watch ended; reconnecting");
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            Ok(Err(e)) if !reconnectable(&e) => return Err(e.into()),
            _ => {}
        }
        if reopen {
            continue;
        }
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            _ = tokio::time::sleep(retry) => {},
        }
    }
}

async fn apply(
    node: Arc<Node>,
    mut receive: tokio::sync::mpsc::Receiver<Assembled>,
    stop: CancellationToken,
) -> Result<()> {
    loop {
        let assembled = tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            assembled = receive.recv() => assembled,
        };
        match assembled {
            None => return Ok(()),
            Some(Assembled::Set(snapshot)) => node.reconcile(snapshot).await?,
            Some(Assembled::Invalid(revision)) => node.refuse_invalid(revision),
            Some(Assembled::Pending) => {}
        }
    }
}

/// What an assignment part completes.
#[derive(Debug, PartialEq)]
pub(crate) enum Assembled {
    /// More parts of the set follow.
    Pending,
    /// The set's last part arrived.
    Set(p::AssignmentSnapshot),
    /// A part of this snapshot revision broke the placement rule or the set's order; the set is
    /// dropped and refused as invalid.
    Invalid(u64),
}

/// Assembles the parts of one set as they arrive on one stream. Part 0 starts a set and drops an
/// incomplete one; after an invalid part, the rest of its set is skipped until the next part 0.
#[derive(Default)]
pub(crate) struct Assembly {
    /// The set so far, its next part and its part count.
    set: Option<(p::AssignmentSnapshot, u32, u32)>,
    /// The revision of a set dropped as invalid.
    dropped: Option<u64>,
}

impl Assembly {
    pub(crate) fn add(&mut self, part: p::AssignmentPart) -> Assembled {
        let revision = part.snapshot_revision;
        if part.part == 0 {
            self.set = None;
            self.dropped = None;
        } else if self.set.is_none() && self.dropped == Some(revision) {
            return Assembled::Pending;
        }
        let valid = part.encoded_len() <= PART_BYTES
            && (1..=MAX_PARTS as u32).contains(&part.part_count)
            && entries_fit(&part.search)
            && match &self.set {
                None => part.part == 0,
                Some((set, next, count)) => {
                    part.part == *next
                        && part.part_count == *count
                        && revision == set.snapshot_revision
                        && part.node == set.node
                }
            };
        if !valid {
            self.set = None;
            self.dropped = Some(revision);
            return Assembled::Invalid(revision);
        }
        let (set, next, count) = self.set.get_or_insert_with(|| {
            (
                p::AssignmentSnapshot {
                    node: part.node.clone(),
                    snapshot_revision: revision,
                    ..Default::default()
                },
                0,
                part.part_count,
            )
        });
        set.search.extend(part.search);
        *next += 1;
        if next == count {
            Assembled::Set(self.set.take().expect("set").0)
        } else {
            Assembled::Pending
        }
    }
}

/// The last full readiness report Control applied, with the generation Control gave it. Heartbeats carry the
/// generation while the node's readiness still equals the report, which renews readiness without resending the
/// report. A report that failed, or that Control answered with generation 0 because it did not apply it, is not kept:
/// the next heartbeat sends it again.
#[derive(Default)]
struct Reporter {
    accepted: Mutex<Option<(p::ReportReadinessRequest, u64)>>,
    wake: tokio::sync::Notify,
}

impl Reporter {
    /// The generation a heartbeat carries. A readiness without an applied report equal to it carries 0 and wakes the
    /// report task, once for this heartbeat. While node state is busy, the readiness cannot be read and the last
    /// generation stands; the operation holding it signals a change when it finishes.
    fn attest(&self, current: Option<p::ReportReadinessRequest>) -> u64 {
        let accepted = self.accepted.lock().expect("readiness reporter");
        match (current, accepted.as_ref()) {
            (None, Some((_, generation))) => *generation,
            (Some(current), Some((report, generation))) if current == *report => *generation,
            _ => {
                self.wake.notify_one();
                0
            }
        }
    }
}

async fn report(
    node: Arc<Node>,
    platform: Platform,
    reporter: Arc<Reporter>,
    stop: CancellationToken,
) -> Result<()> {
    let mut changes = node.subscribe();
    loop {
        let n = node.clone();
        let (ready, ended) = tokio::task::spawn_blocking(move || n.readiness_sample()).await?;
        if stop.is_cancelled() {
            return Ok(());
        }
        // The generation of this readiness, when Control already applied a report equal to it.
        let mut generation = reporter
            .accepted
            .lock()
            .expect("readiness reporter")
            .as_ref()
            .filter(|(report, _)| *report == ready)
            .map(|(_, generation)| *generation);
        if generation.is_none() {
            *reporter.accepted.lock().expect("readiness reporter") = None;
            // One client stream is one report; Control applies it only when the stream ends.
            let parts = corfedo_protocol::parts::readiness_parts(ready.clone());
            let response = platform
                .fleet()
                .report_readiness(platform.request(tokio_stream::iter(parts)))
                .await;
            match response {
                Ok(r) => {
                    let r = r.into_inner();
                    ensure!(r.incarnation_accepted, "readiness incarnation fenced");
                    // Generation 0 answers a report Control did not apply, as when its manifest is behind the
                    // node's snapshot: like a deferred report, the next heartbeat wakes this task to send it again.
                    if r.readiness_generation == 0 {
                        tracing::debug!(
                            snapshot_revision = ready.snapshot_revision,
                            "readiness report not applied"
                        );
                    } else {
                        *reporter.accepted.lock().expect("readiness reporter") =
                            Some((ready, r.readiness_generation));
                        generation = Some(r.readiness_generation);
                    }
                }
                // The next heartbeat finds no applied report and wakes this task again.
                Err(e) if reconnectable(&e) => {
                    tracing::debug!(code = ?e.code(), error = %e, "readiness report deferred")
                }
                Err(e) => return Err(e.into()),
            }
        }
        // Control applied a report in which the first loads have ended.
        if ended && generation.is_some() {
            node.readiness.set_loaded();
        }
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            changed = changes.changed() => { changed?; },
            _ = reporter.wake.notified() => {},
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/search_parts.rs"]
mod parts_tests;
