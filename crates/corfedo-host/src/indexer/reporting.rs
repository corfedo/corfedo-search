//! Bounded, single-flight delivery of immutable durable reports, independent of renewal.
use super::*;
use tokio::time::Instant;

#[derive(Default)]
struct Schedule {
    due: Option<Instant>,
    failures: u32,
    active: bool,
}

#[derive(Default)]
pub(super) struct Reporting {
    entries: Mutex<BTreeMap<String, Schedule>>,
}

struct Flight {
    indexer: Arc<Indexer>,
    id: String,
}

impl Drop for Flight {
    fn drop(&mut self) {
        if let Some(entry) = self
            .indexer
            .reporting
            .entries
            .lock()
            .expect("report schedule")
            .get_mut(&self.id)
        {
            entry.active = false;
        }
    }
}

impl Indexer {
    pub async fn replay(self: &Arc<Self>) -> Result<()> {
        self.replay_until(CancellationToken::new(), false).await
    }

    pub(super) async fn replay_until(
        self: &Arc<Self>,
        stop: CancellationToken,
        continuous: bool,
    ) -> Result<()> {
        let mut tasks = tokio::task::JoinSet::new();
        let mut tick = tokio::time::interval(interval(self.config.common.retry_ms)?);
        let mut exhausted = false;
        let mut attempted = std::collections::BTreeSet::new();
        let mut result = Ok(());
        loop {
            if stop.is_cancelled() || (!continuous && exhausted && tasks.is_empty()) {
                break;
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = joined
                        .expect("report task")
                        .map_err(anyhow::Error::from)
                        .and_then(|value| value)
                    {
                        result = Err(error);
                        break;
                    }
                }
                _ = tick.tick(), if continuous || !exhausted => {
                    let pending = match self.pending().await {
                        Ok(pending) => pending,
                        Err(error) => {
                            result = Err(error);
                            break;
                        }
                    };
                    let mut entries = self.reporting.entries.lock().expect("report schedule");
                    entries.retain(|id, entry| entry.active || pending.contains_key(id));
                    let mut available = 2usize
                        .saturating_sub(entries.values().filter(|entry| entry.active).count());
                    let mut due: Vec<_> = pending
                        .into_iter()
                        .filter_map(|(id, report)| {
                            let entry = entries.entry(id.clone()).or_default();
                            ((continuous || !attempted.contains(&id))
                                && !entry.active
                                && entry.due.is_none_or(|due| due <= Instant::now()))
                            .then_some((entry.due, id, report))
                        })
                        .collect();
                    exhausted = due.is_empty();
                    due.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
                    for (_, id, report) in due {
                        if available == 0 {
                            break;
                        }
                        available -= 1;
                        if !continuous {
                            attempted.insert(id.clone());
                        }
                        entries.get_mut(&id).expect("report schedule").active = true;
                        let flight = Flight {
                            indexer: self.clone(),
                            id,
                        };
                        let stop = stop.clone();
                        tasks.spawn(async move {
                            flight
                                .indexer
                                .clone()
                                .report_one(&flight.id, report, stop)
                                .await
                        });
                    }
                }
            }
        }
        if result.is_err() {
            self.drain();
        }
        // An acknowledged removal must finish its flush before process ownership is released.
        stop.cancel();
        while let Some(joined) = tasks.join_next().await {
            if let Err(error) = joined.map_err(anyhow::Error::from).and_then(|value| value)
                && result.is_ok()
            {
                result = Err(error);
            }
        }
        result
    }

    /// Counts a retired report by the platform's decision: a received report is handed over to
    /// validation, an accepted or recorded one completed or failed by its outcome, and a fenced,
    /// rejected or revoked one refused.
    fn count(&self, report: &p::CompleteBuildRequest, decision: p::CompletionDecision) {
        let manifest = matches!(
            report.outcome,
            Some(p::complete_build_request::Outcome::Manifest(_))
        );
        let mut s = self.state.lock().expect("indexer state");
        match decision {
            p::CompletionDecision::Received => s.handed_over += 1,
            p::CompletionDecision::AlreadyAccepted | p::CompletionDecision::FailureRecorded => {
                if manifest {
                    s.completed += 1;
                } else {
                    s.failed += 1;
                }
            }
            _ => s.refused += 1,
        }
    }

    async fn report_one(
        self: Arc<Self>,
        id: &str,
        report: p::CompleteBuildRequest,
        stop: CancellationToken,
    ) -> Result<()> {
        let mut client = self.platform.builds();
        let response = tokio::select! {
            biased;
            _ = stop.cancelled() => return Ok(()),
            response = client.complete_build(self.platform.request(report.clone())) => response,
        };
        let delay = match response {
            Ok(response) => {
                let response = response.into_inner();
                let decision = p::CompletionDecision::try_from(response.decision)?;
                match decision {
                    p::CompletionDecision::AlreadyAccepted
                    | p::CompletionDecision::Fenced
                    | p::CompletionDecision::Received
                    | p::CompletionDecision::Rejected
                    | p::CompletionDecision::Revoked
                    | p::CompletionDecision::FailureRecorded => {
                        let outbox = self.outbox.clone();
                        let retired = id.to_owned();
                        // A report delivered again from a stale pending list is counted once,
                        // by the delivery that retired it.
                        if tokio::task::spawn_blocking(move || outbox.retire(&retired)).await?? {
                            self.count(&report, decision);
                        }
                        if let Some(authority) = report.authority.as_ref()
                            && authority.node.as_ref() == Some(&(&self.identity).into())
                            && let Some(build) = authority.build.as_ref()
                            && let Ok(build) = BuildAttemptIdentity::try_from(build)
                            && let Some(active) = self
                                .state
                                .lock()
                                .expect("indexer state")
                                .active
                                .get_mut(&build)
                            && let Some(ack) = active.report_ack.take()
                        {
                            let _ = ack.send(decision);
                        }
                        return Ok(());
                    }
                    _ => anyhow::bail!("completion conflict or invalid acknowledgment"),
                }
            }
            // Endpoint timeouts and dropped Control connections; retry the same immutable report.
            Err(error) if corfedo_runtime::reconnectable(&error) => {
                let mut entries = self.reporting.entries.lock().expect("report schedule");
                let entry = entries.get_mut(id).expect("report schedule");
                entry.failures = entry.failures.saturating_add(1);
                let base = u64::from(self.config.common.retry_ms)
                    .saturating_mul(1u64 << entry.failures.saturating_sub(1).min(20))
                    .min(30_000);
                // Stable per-report jitter also makes fault timing reproducible.
                let seed = id.bytes().fold(u64::from(entry.failures), |value, byte| {
                    value.wrapping_mul(31).wrapping_add(u64::from(byte))
                });
                Duration::from_millis((base + seed % (base / 5 + 1)).min(30_000))
            }
            Err(error) => return Err(error.into()),
        };
        self.reporting
            .entries
            .lock()
            .expect("report schedule")
            .get_mut(id)
            .expect("report schedule")
            .due = Some(Instant::now() + delay);
        Ok(())
    }
}
