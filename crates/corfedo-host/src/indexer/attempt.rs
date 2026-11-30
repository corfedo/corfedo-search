//! A build attempt from its claim to its terminal report: it fetches the revision, through the repository cache when
//! the node has one, builds the artifacts within the node's memory budget, uploads them within the output budget,
//! reports progress, and persists its completion in the outbox, then waits for the delivery decision. An attempt
//! cancelled after persisting its completion stops waiting without a decision; the durable report stays in the outbox
//! for replay.
use super::{Indexer, assignment::Assignment, cache, git};
use anyhow::Result;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// A failed attempt: its kind and the diagnostics that name its cause.
#[derive(Debug)]
struct Failure {
    kind: p::BuildFailureKind,
    diagnostics: Vec<p::Diagnostic>,
}

/// Diagnostic messages are bounded; the platform shows them to repository administrators.
const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 1024;
impl From<p::BuildFailureKind> for Failure {
    fn from(kind: p::BuildFailureKind) -> Self {
        let (code, message) = match kind {
            p::BuildFailureKind::Fetch => {
                ("fetch-failed", "repository revision could not be fetched")
            }
            p::BuildFailureKind::Extraction => ("build-failed", "build failed"),
            p::BuildFailureKind::Storage => (
                "storage-failed",
                "artifacts could not be published to storage",
            ),
            p::BuildFailureKind::Cancelled => {
                ("build-cancelled", "build was cancelled or its lease ended")
            }
            p::BuildFailureKind::ResourceLimit => (
                "build-resource-budget",
                "build exceeds memory or output admission",
            ),
            p::BuildFailureKind::Internal | p::BuildFailureKind::Unspecified => {
                ("internal-error", "indexer failed internally")
            }
        };
        Self {
            kind,
            diagnostics: vec![p::Diagnostic {
                code: code.into(),
                message: message.into(),
                path: None,
            }],
        }
    }
}

impl Failure {
    /// A build error reports the indexer's own diagnostic when it has one, else its error chain.
    fn build(error: &anyhow::Error) -> Self {
        let (code, mut message, path) = match error.downcast_ref::<corfedo_indexer::BuildError>() {
            Some(corfedo_indexer::BuildError(d)) => (
                d.code.clone(),
                d.message.clone(),
                d.path.as_ref().map(|p| p.as_str().into()),
            ),
            None => ("build-error".into(), format!("{error:#}"), None),
        };
        if message.len() > MAX_DIAGNOSTIC_MESSAGE_BYTES {
            message.truncate(message.floor_char_boundary(MAX_DIAGNOSTIC_MESSAGE_BYTES));
        }
        Self {
            kind: p::BuildFailureKind::Extraction,
            diagnostics: vec![p::Diagnostic {
                code,
                message,
                path,
            }],
        }
    }
}

impl Indexer {
    pub(super) async fn execute(
        self: Arc<Self>,
        assignment: Assignment,
        progress: Arc<Mutex<p::BuildProgress>>,
        cancel: CancellationToken,
    ) -> Result<Option<bool>> {
        let authority = p::AttemptAuthority {
            node: Some((&self.identity).into()),
            build: Some((&assignment.content.build).into()),
        };
        let index_cancel = corfedo_indexer::Cancellation::default();
        let monitor_done = CancellationToken::new();
        let execution_done = CancellationToken::new();
        let fence = Arc::new(Mutex::new(assignment.expiry));
        let monitor = {
            let this = self.clone();
            let authority = authority.clone();
            let cancel = cancel.clone();
            let done = monitor_done.clone();
            let index_cancel = index_cancel.clone();
            let expiry = fence.clone();
            let credential_expiry = assignment.credential_expiry;
            let execution_done = execution_done.clone();
            tokio::spawn(async move {
                this.monitor(
                    authority,
                    cancel,
                    index_cancel,
                    done,
                    expiry,
                    credential_expiry,
                    execution_done,
                )
                .await
            })
        };
        let reporter = {
            let this = self.clone();
            let authority = authority.clone();
            let progress = progress.clone();
            let cancel = cancel.clone();
            let index_cancel = index_cancel.clone();
            let done = execution_done.clone();
            tokio::spawn(async move {
                this.report_progress(authority, progress, cancel, index_cancel, done)
                    .await
            })
        };
        let result = self
            .pipeline(
                &assignment,
                &progress,
                &cancel,
                &index_cancel,
                &fence,
                &execution_done,
            )
            .await;
        execution_done.cancel();
        reporter.await?;
        let success = result.is_ok();
        let outcome = match result {
            Ok(manifest) => p::complete_build_request::Outcome::Manifest((&manifest).into()),
            Err(failure) => {
                let failure = if cancel.is_cancelled() {
                    p::BuildFailureKind::Cancelled.into()
                } else {
                    failure
                };
                p::complete_build_request::Outcome::Failure(p::BuildFailure {
                    kind: failure.kind as i32,
                    diagnostics: failure.diagnostics,
                })
            }
        };
        progress.lock().expect("progress").phase = p::BuildPhase::Reporting as i32;
        let completion = p::CompleteBuildRequest {
            authority: Some(authority),
            completion_id: uuid::Uuid::new_v4().as_bytes().to_vec(),
            outcome: Some(outcome),
        };
        let (ack, receipt) = tokio::sync::oneshot::channel();
        self.state
            .lock()
            .expect("indexer state")
            .active
            .get_mut(&assignment.content.build)
            .expect("active attempt")
            .report_ack = Some(ack);
        let outbox = self.outbox.clone();
        let persisted = tokio::task::spawn_blocking(move || outbox.persist(&completion)).await;
        let delivered = if matches!(&persisted, Ok(Ok(()))) {
            tokio::select! {
                decision = receipt => Some(decision?),
                _ = cancel.cancelled() => None,
            }
        } else {
            None
        };
        monitor_done.cancel();
        monitor.await?;
        persisted??;
        Ok(match delivered {
            Some(p::CompletionDecision::AlreadyAccepted) => Some(success),
            Some(p::CompletionDecision::Received) => None,
            _ => Some(false),
        })
    }

    async fn report_progress(
        &self,
        authority: p::AttemptAuthority,
        progress: Arc<Mutex<p::BuildProgress>>,
        cancel: CancellationToken,
        index_cancel: corfedo_indexer::Cancellation,
        done: CancellationToken,
    ) {
        let mut ticker = tokio::time::interval(Duration::from_millis(
            self.config.common.heartbeat_ms.into(),
        ));
        let mut sequence = 0;
        let mut last = None;
        loop {
            // Once execution has ended, one last report carries the final counters, such as the uploaded bytes, before completion.
            let finished = tokio::select! {
                biased;
                _ = done.cancelled() => true,
                _ = ticker.tick() => false,
            };
            if cancel.is_cancelled() {
                break;
            }
            let value = *progress.lock().expect("progress");
            if last.as_ref() != Some(&value) {
                sequence += 1;
                let mut client = self.platform.builds();
                let report = client.report_build_progress(self.platform.request(
                    p::ReportBuildProgressRequest {
                        authority: Some(authority.clone()),
                        sequence,
                        progress: Some(value),
                    },
                ));
                // A report interrupted by the end of execution is superseded by the last one, under the next sequence.
                let result = if finished {
                    report.await
                } else {
                    tokio::select! {
                        biased;
                        _ = done.cancelled() => continue,
                        result = report => result,
                    }
                };
                match result {
                    Ok(r) if r.get_ref().decision == p::LeaseDecision::Accepted as i32 => {
                        last = Some(value)
                    }
                    Err(e) if corfedo_runtime::reconnectable(&e) => {}
                    _ => {
                        cancel.cancel();
                        index_cancel.cancel();
                    }
                }
            }
            if finished || cancel.is_cancelled() {
                break;
            }
        }
    }

    async fn pipeline(
        &self,
        assignment: &Assignment,
        progress: &Arc<Mutex<p::BuildProgress>>,
        cancel: &CancellationToken,
        index_cancel: &corfedo_indexer::Cancellation,
        fence: &Arc<Mutex<tokio::time::Instant>>,
        execution_done: &CancellationToken,
    ) -> std::result::Result<ArtifactReference, Failure> {
        let clone = assignment.wire.clone_configuration.as_ref().expect("clone");
        let work = self.config.common.data_dir.join("work");
        let credential = clone
            .credential
            .as_ref()
            .and_then(|c| c.method.as_ref())
            .map(
                |p::clone_credential::Method::HttpBasic(basic)| git::BasicCredential {
                    username: &basic.username,
                    password: &basic.password,
                },
            );
        let git_options = git::GitOptions {
            timeout: Duration::from_millis(self.config.git_timeout_ms.into()),
            ca_bundle: self.config.git_ca_bundle.as_deref(),
        };

        // Fetch the revision, through the repository cache when the node has one.
        let revision = &assignment.content.revision;
        let key = cache::EntryKey {
            tenant: assignment.content.tenant_id,
            repository: assignment.content.repository_id,
        };
        let checkout = match &self.cache {
            Some(cache) => {
                let lease = tokio::select! {
                    lease = cache.lock(key) => lease.map_err(|_| p::BuildFailureKind::Internal)?,
                    _ = cancel.cancelled() => return Err(p::BuildFailureKind::Cancelled.into()),
                };
                let checkout = git::GitCheckout::acquire_cached(
                    &work,
                    &lease.path,
                    &clone.url,
                    clone.fetch_ref.as_deref(),
                    revision,
                    credential,
                    git_options,
                    cancel,
                )
                .await
                .map_err(|_| p::BuildFailureKind::Fetch)?;
                if checkout.cached() {
                    record(cache, key, lease)
                        .await
                        .map_err(|_| p::BuildFailureKind::Internal)?;
                }
                checkout
            }
            None => git::GitCheckout::acquire(
                &work,
                &clone.url,
                clone.fetch_ref.as_deref(),
                revision,
                credential,
                git_options,
                cancel,
            )
            .await
            .map_err(|_| p::BuildFailureKind::Fetch)?,
        };

        let cached = checkout.cached();
        let outcome = async {
            // Build the artifacts on a blocking thread, reporting its phases and counters as build
            // progress.
            let mut options = assignment.options.clone();
            options.output = checkout.output();
            options.committed_at = checkout.committed_at();
            let root = checkout.root();
            let cancellation = index_cancel.clone();
            let report = progress.clone();
            let memory = self.memory.clone();
            let output = tokio::task::spawn_blocking(move || {
                corfedo_indexer::build_with_memory(
                    &root,
                    &options,
                    &cancellation,
                    |p| {
                        if p.phase == corfedo_indexer::BuildPhase::WaitingMemory {
                            tracing::debug!(
                                name: "corfedo_build_memory_wait",
                                bytes = p.memory_estimate_bytes,
                                "build waiting for memory admission"
                            );
                        }
                        if p.phase == corfedo_indexer::BuildPhase::Extract && p.files_read == 0 {
                            tracing::debug!(
                                name: "corfedo_build_memory_admitted",
                                bytes = p.memory_estimate_bytes,
                                "build memory admitted"
                            );
                        }
                        let mut report = report.lock().expect("progress");
                        report.phase = match p.phase {
                            corfedo_indexer::BuildPhase::Inventory
                            | corfedo_indexer::BuildPhase::WaitingMemory
                            | corfedo_indexer::BuildPhase::Extract => p::BuildPhase::Extracting,
                            corfedo_indexer::BuildPhase::Encode
                            | corfedo_indexer::BuildPhase::Complete => p::BuildPhase::Indexing,
                        } as i32;
                        report.files_processed = p.files_read;
                        report.bytes_processed = p.bytes_read;
                        report.symbols_extracted = p.symbols;
                    },
                    &memory,
                )
            })
            .await
            .map_err(|_| p::BuildFailureKind::Internal)?
            .map_err(|error| match error.downcast_ref::<MemoryError>() {
                Some(MemoryError::Cancelled) => p::BuildFailureKind::Cancelled.into(),
                Some(_) => p::BuildFailureKind::ResourceLimit.into(),
                None => {
                    tracing::warn!(
                        name: "corfedo_build_failed",
                        error = format!("{error:#}"),
                        "build failed"
                    );
                    Failure::build(&error)
                }
            })?;

            // A build publishes at most 4096 artifacts besides its manifest. Each object fits the
            // object size limit, and together they fit the assignment's output budget.
            if output.artifacts.len() > 4096 {
                return Err(p::BuildFailureKind::ResourceLimit.into());
            }
            let total = output
                .artifacts
                .iter()
                .map(|(r, _)| r)
                .chain(std::iter::once(&output.manifest_reference))
                .try_fold(0u64, |total, reference| {
                    if reference.size_bytes() > corfedo_storage::MAX_OBJECT_BYTES {
                        return None;
                    }
                    total
                        .checked_add(reference.size_bytes())
                        .filter(|sum| *sum <= assignment.wire.max_output_bytes)
                });
            if total.is_none() {
                return Err(p::BuildFailureKind::ResourceLimit.into());
            }

            // Upload the artifacts and then the manifest, stopping once the build is cancelled or
            // its credential or lease runs out.
            progress.lock().expect("progress").phase = p::BuildPhase::Uploading as i32;
            let storage = &self.stores[&assignment.options.backend];
            for (reference, path) in
                output
                    .artifacts
                    .iter()
                    .map(|(a, p)| (a, p))
                    .chain(std::iter::once((
                        &output.manifest_reference,
                        &output.manifest_path,
                    )))
            {
                if cancel.is_cancelled()
                    || assignment
                        .credential_expiry
                        .is_some_and(|at| tokio::time::Instant::now() >= at)
                    || tokio::time::Instant::now() >= *fence.lock().expect("lease fence")
                {
                    return Err(p::BuildFailureKind::Cancelled.into());
                }
                // Storage verifies actual streamed length/hash against this bounded descriptor.
                if progress
                    .lock()
                    .expect("progress")
                    .bytes_uploaded
                    .checked_add(reference.size_bytes())
                    .is_none_or(|bytes| bytes > assignment.wire.max_output_bytes)
                {
                    return Err(p::BuildFailureKind::ResourceLimit.into());
                }
                storage
                    .publish_cancellable(path, reference, index_cancel.transfer_cancellation())
                    .await
                    .map_err(|_| p::BuildFailureKind::Storage)?;
                progress.lock().expect("progress").bytes_uploaded += reference.size_bytes();
            }

            if cancel.is_cancelled()
                || assignment
                    .credential_expiry
                    .is_some_and(|at| tokio::time::Instant::now() >= at)
                || tokio::time::Instant::now() >= *fence.lock().expect("lease fence")
            {
                return Err(p::BuildFailureKind::Cancelled.into());
            }
            // All blocking indexing and publication consumers have joined before checkout destruction.
            Ok(output.manifest_reference)
        }
        .await;

        // Scratch cleanup uses no clone credential; it must not end live reporting authority.
        execution_done.cancel();
        checkout
            .close()
            .await
            .map_err(|_| p::BuildFailureKind::Internal)?;

        if let (Ok(_), true, Some(cache)) = (&outcome, cached, &self.cache) {
            // The build's result does not depend on the cache; a failed update only costs the next build a larger fetch.
            if let Err(error) = self.commit_cached(cache, key, revision, git_options).await {
                tracing::warn!(name: "corfedo_repository_cache_update_failed", error = %error, "repository cache update failed");
            }
        }
        outcome
    }

    async fn commit_cached(
        &self,
        cache: &Arc<cache::RepositoryCache>,
        key: cache::EntryKey,
        revision: &SourceRevision,
        options: git::GitOptions<'_>,
    ) -> Result<()> {
        let lease = cache.lock(key).await?;
        git::GitCheckout::commit_cached(&lease.path, revision, options, &CancellationToken::new())
            .await?;
        record(cache, key, lease).await?;
        let cache = cache.clone();
        tokio::task::spawn_blocking(move || cache.evict()).await?
    }
}

/// Records the entry's use and size off the reactor, then releases its lease.
async fn record(
    cache: &Arc<cache::RepositoryCache>,
    key: cache::EntryKey,
    lease: cache::EntryLease,
) -> Result<()> {
    let cache = cache.clone();
    tokio::task::spawn_blocking(move || cache.record(key, &lease)).await?
}

#[cfg(test)]
#[path = "../../tests/unit/indexer_failure.rs"]
mod failure_tests;
