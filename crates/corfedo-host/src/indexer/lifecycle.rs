//! The run loop and process phase: registration with Control, heartbeats, build claims within the free slots and
//! pending-result capacity, the attempt tasks, drain and shutdown.
use super::{Active, Indexer};
use anyhow::{Result, ensure};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::{ProcessState, interval};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

impl Indexer {
    pub fn drain(&self) {
        let mut s = self.state.lock().expect("indexer state");
        s.drain_requested = true;
        s.phase = ProcessState::Draining;
    }

    fn capabilities(&self) -> p::IndexerCapabilities {
        p::IndexerCapabilities {
            slots: self.config.slots,
            max_build_memory_bytes: self.config.max_build_memory_bytes,
            cache_id: self
                .cache
                .as_ref()
                .map(|cache| cache.id().as_bytes().to_vec())
                .unwrap_or_default(),
            output_revision: corfedo_indexer::OUTPUT_REVISION,
        }
    }

    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) -> Result<()> {
        let mut tasks: tokio::task::JoinSet<(BuildAttemptIdentity, Option<bool>, Result<()>)> =
            tokio::task::JoinSet::new();
        let reporting_stop = CancellationToken::new();
        let mut reports = {
            let indexer = self.clone();
            let stop = reporting_stop.clone();
            tokio::spawn(async move { indexer.replay_until(stop, true).await })
        };
        let mut reports_joined = false;
        let mut purges = match self.cache.clone() {
            Some(cache) => tokio::spawn(self.clone().purge_until(cache)),
            None => tokio::spawn(std::future::pending::<Result<()>>()),
        };
        let mut heartbeat = interval(self.config.common.heartbeat_ms)?;
        let mut sequence = 0u64;
        let mut next_heartbeat = tokio::time::Instant::now();
        let mut next_claim = tokio::time::Instant::now();
        let retry = interval(self.config.common.retry_ms)?;
        let mut reconnect = corfedo_runtime::Reconnect::new(retry);
        let mut shutdown_at = None;
        let result: Result<()> = async {
            loop {
                self.readiness
                    .set_registered(self.phase() == ProcessState::Running);
                if shutdown.is_cancelled() && shutdown_at.is_none() {
                    self.drain();
                    shutdown_at = Some(
                        tokio::time::Instant::now()
                            + Duration::from_millis(self.config.common.shutdown_ms.into()),
                    );
                }
                if shutdown_at.is_some_and(|at| tokio::time::Instant::now() >= at) {
                    break;
                }
                if self.phase() == ProcessState::Draining && shutdown_at.is_none() {
                    shutdown_at = Some(
                        tokio::time::Instant::now()
                            + Duration::from_millis(self.config.common.shutdown_ms.into()),
                    );
                }
                if self.phase() == ProcessState::Draining
                    && tasks.is_empty()
                    && self.pending().await?.is_empty()
                {
                    break;
                }
                if self.phase() == ProcessState::Reregistering {
                    let registered = self
                        .platform
                        .lifecycle()
                        .register_node(self.platform.request(p::RegisterNodeRequest {
                            node: Some((&self.identity).into()),
                            role: p::NodeRole::Indexer as i32,
                            engine_release: corfedo_runtime::compatibility::ENGINE_RELEASE.into(),
                            supported_protocol_versions:
                                corfedo_protocol::INDEXER_PROTOCOL_VERSIONS.to_vec(),
                            advertised_endpoint: String::new(),
                            supported_artifact_formats:
                                corfedo_runtime::compatibility::artifact_formats(),
                            storage_backends: self.stores.keys().cloned().collect(),
                            capacity: Some(p::register_node_request::Capacity::Indexer(
                                self.capabilities(),
                            )),
                            zone: self.config.common.zone.clone().unwrap_or_default(),
                        }))
                        .await;
                    match registered {
                        Ok(r) => {
                            if reconnect.reset() {
                                tracing::info!(
                                    name: "corfedo_control_recovered",
                                    "registered with control after a retry"
                                );
                            }
                            let ack = r.into_inner();
                            corfedo_runtime::compatibility::validate_acceptance(
                                &ack,
                                p::NodeRole::Indexer,
                            )?;
                            heartbeat = interval(ack.heartbeat_interval_ms)?;
                            self.heartbeat_ms
                                .store(ack.heartbeat_interval_ms, Ordering::Relaxed);
                            {
                                let mut s = self.state.lock().expect("indexer state");
                                s.drain_requested |= shutdown.is_cancelled();
                                s.phase = if s.drain_requested {
                                    ProcessState::Draining
                                } else {
                                    ProcessState::Running
                                };
                            }
                            next_heartbeat = tokio::time::Instant::now() + heartbeat;
                        }
                        Err(e) if corfedo_runtime::reconnectable(&e) => {
                            let wait = reconnect.next_wait();
                            tracing::warn!(
                                name: "corfedo_control_unavailable",
                                code = ?e.code(),
                                error = %e,
                                retry_ms = wait.as_millis() as u64,
                                "control registration failed; retrying"
                            );
                            tokio::select! {
                                _ = shutdown.cancelled() => {
                                    self.drain();
                                }
                                _ = tokio::time::sleep(wait) => {}
                            }
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                tokio::select! {
                    _ = shutdown.cancelled(), if shutdown_at.is_none() => {}
                    _ = async {
                        if let Some(at) = shutdown_at {
                            tokio::time::sleep_until(at).await
                        } else {
                            std::future::pending().await
                        }
                    } => break,
                    result = tasks.join_next(), if !tasks.is_empty() => {
                        let (build, success, result) = result.expect("attempt task")?;
                        {
                            let mut s = self.state.lock().expect("indexer state");
                            s.active.remove(&build);
                            if result.is_ok() {
                                match success {
                                    Some(true) => s.completed += 1,
                                    Some(false) => s.failed += 1,
                                    None => s.handed_over += 1,
                                }
                            }
                        }
                        result?;
                        next_claim = tokio::time::Instant::now();
                    }
                    _ = tokio::time::sleep_until(next_heartbeat) => {
                        sequence += 1;
                        let response = self
                            .platform
                            .lifecycle()
                            .heartbeat(self.platform.request(p::HeartbeatRequest {
                                node: Some((&self.identity).into()),
                                sequence,
                                indexer: Some(self.activity()),
                                readiness_generation: 0,
                            }))
                            .await;
                        match response {
                            Ok(r) => {
                                let ack = r.into_inner();
                                heartbeat = interval(ack.heartbeat_interval_ms)?;
                                self.heartbeat_ms
                                    .store(ack.heartbeat_interval_ms, Ordering::Relaxed);
                                match p::LifecycleDecision::try_from(ack.decision)? {
                                    p::LifecycleDecision::Accepted => {}
                                    p::LifecycleDecision::Reregister => {
                                        self.state.lock().expect("indexer state").phase =
                                            ProcessState::Reregistering
                                    }
                                    _ => anyhow::bail!("indexer fenced"),
                                }
                            }
                            Err(e) if corfedo_runtime::reconnectable(&e) => {
                                tracing::warn!(
                                    name: "corfedo_control_lost",
                                    code = ?e.code(),
                                    error = %e,
                                    "control heartbeat failed; registering again"
                                );
                                self.state.lock().expect("indexer state").phase =
                                    ProcessState::Reregistering
                            }
                            Err(e) => return Err(e.into()),
                        }
                        next_heartbeat = tokio::time::Instant::now() + heartbeat;
                    }
                    result = &mut reports => {
                        reports_joined = true;
                        result??;
                        anyhow::bail!("report delivery stopped");
                    }
                    result = &mut purges => {
                        result??;
                        anyhow::bail!("cache purge polling stopped");
                    }
                    _ = tokio::time::sleep_until(next_claim),
                        if self.phase() == ProcessState::Running
                            && tasks.len() < self.config.slots as usize =>
                    {
                        let pending = self.pending().await?;
                        let orphaned = {
                            let state = self.state.lock().expect("indexer state");
                            pending
                                .values()
                                .filter(|report| {
                                    report
                                        .authority
                                        .as_ref()
                                        .and_then(|a| a.build.as_ref())
                                        .and_then(|b| BuildAttemptIdentity::try_from(b).ok())
                                        .is_none_or(|b| !state.active.contains_key(&b))
                                })
                                .count()
                        };
                        if orphaned + tasks.len() >= self.config.max_pending_results {
                            next_claim = tokio::time::Instant::now()
                                + interval(self.config.common.retry_ms)?;
                            continue;
                        }
                        let available = (self.config.slots as usize - tasks.len())
                            .min(self.config.max_pending_results - orphaned - tasks.len())
                            as u32;
                        if let Some(cache) = self.cache.clone() {
                            tokio::task::spawn_blocking(move || cache.evict()).await??;
                        }
                        let response = self
                            .platform
                            .builds()
                            .claim_builds(self.platform.request(p::ClaimBuildsRequest {
                                node: Some((&self.identity).into()),
                                available_slots: available,
                            }))
                            .await;
                        match response {
                            Ok(r) => {
                                let response = r.into_inner();
                                ensure!(
                                    response.assignments.len() <= available as usize,
                                    "coordinator exceeded claim capacity"
                                );
                                next_claim = tokio::time::Instant::now()
                                    + interval(response.retry_after_ms)?;
                                let mut assignments = vec![];
                                let mut identities = std::collections::BTreeSet::new();
                                for wire in response.assignments {
                                    let a = self.validate(wire)?;
                                    ensure!(
                                        identities.insert(a.content.build)
                                            && !self
                                                .state
                                                .lock()
                                                .expect("indexer state")
                                                .active
                                                .contains_key(&a.content.build)
                                            && !pending.values().any(|p| p
                                                .authority
                                                .as_ref()
                                                .and_then(|a| a.build.as_ref())
                                                .is_some_and(|b| *b.build_id
                                                    == *a
                                                        .content
                                                        .build
                                                        .build_id
                                                        .as_uuid()
                                                        .as_bytes()
                                                    && b.attempt == a.content.build.attempt.get())),
                                        "duplicate active/pending attempt"
                                    );
                                    assignments.push(a);
                                }
                                for assignment in assignments {
                                    let build = assignment.content.build;
                                    let progress = Arc::new(Mutex::new(p::BuildProgress {
                                        phase: p::BuildPhase::Fetching as i32,
                                        ..Default::default()
                                    }));
                                    let cancel = CancellationToken::new();
                                    self.state.lock().expect("indexer state").active.insert(
                                        build,
                                        Active {
                                            progress: progress.clone(),
                                            cancel: cancel.clone(),
                                            report_ack: None,
                                        },
                                    );
                                    let this = self.clone();
                                    tasks.spawn(async move {
                                        let result =
                                            this.execute(assignment, progress, cancel).await;
                                        let success = result.as_ref().ok().copied().flatten();
                                        (build, success, result.map(|_| ()))
                                    });
                                }
                            }
                            Err(e) if corfedo_runtime::reconnectable(&e) => {
                                next_claim = tokio::time::Instant::now() + retry
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        {
            let mut s = self.state.lock().expect("indexer state");
            s.phase = ProcessState::Shutdown;
            self.readiness.set_registered(false);
            for a in s.active.values() {
                a.cancel.cancel();
            }
        }
        let mut result = result;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((build, _, attempt)) => {
                    self.state
                        .lock()
                        .expect("indexer state")
                        .active
                        .remove(&build);
                    if let Err(e) = attempt
                        && result.is_ok()
                    {
                        result = Err(e);
                    }
                }
                Err(e) => {
                    if result.is_ok() {
                        result = Err(e.into());
                    }
                }
            }
        }
        reporting_stop.cancel();
        purges.abort();
        if !reports_joined {
            let reported = reports.await.map_err(anyhow::Error::from).and_then(|r| r);
            if let Err(error) = reported
                && result.is_ok()
            {
                result = Err(error);
            }
        }
        result
    }
}
