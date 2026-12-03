//! Build lease renewal: renews an attempt's lease with Control, and the expiry Control acknowledges replaces the
//! deadline of its local authority fence. The attempt is cancelled once the fence passes, while it executes also once
//! its clone credential expires, and when Control rejects the renewal.
use super::Indexer;
use corfedo_protocol::engine as p;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

impl Indexer {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn monitor(
        &self,
        authority: p::AttemptAuthority,
        cancel: CancellationToken,
        index_cancel: corfedo_indexer::Cancellation,
        done: CancellationToken,
        fence: Arc<Mutex<tokio::time::Instant>>,
        credential_expiry: Option<tokio::time::Instant>,
        execution_done: CancellationToken,
    ) {
        loop {
            let expiry = *fence.lock().expect("lease fence");
            let reporting = execution_done.is_cancelled();
            let deadline = if reporting {
                expiry
            } else {
                credential_expiry.map_or(expiry, |c| c.min(expiry))
            };
            let remaining = expiry.saturating_duration_since(tokio::time::Instant::now());
            let renewal = Duration::from_millis(self.config.renewal_ms.into()).min(remaining / 3);
            tokio::select! {
                biased;
                _ = done.cancelled() => break,
                _ = cancel.cancelled() => {
                    index_cancel.cancel();
                    break;
                }
                _ = execution_done.cancelled(), if !reporting => continue,
                _ = tokio::time::sleep_until(deadline) => {
                    cancel.cancel();
                    index_cancel.cancel();
                    break;
                }
                _ = tokio::time::sleep(renewal) => {}
            }
            if tokio::time::Instant::now() >= deadline {
                cancel.cancel();
                index_cancel.cancel();
                break;
            }
            let mut client = self.platform.builds();
            // A renewal in flight when execution ends completes: its acknowledgment holds for the
            // report as well.
            let response = tokio::select! {
                biased;
                _ = done.cancelled() => break,
                response = tokio::time::timeout_at(
                    deadline,
                    client.renew_build_lease(
                        self.platform.request_within(
                            p::RenewBuildLeaseRequest {
                                authority: Some(authority.clone()),
                            },
                            deadline
                                .saturating_duration_since(tokio::time::Instant::now())
                                .min(self.platform.timeout),
                        ),
                    ),
                ) => response,
            };
            // Once execution has ended, only the lease bounds the attempt: a renewal that ran
            // into the credential's expiry meanwhile is retried.
            if !reporting && execution_done.is_cancelled() {
                let expiry = *fence.lock().expect("lease fence");
                if tokio::time::Instant::now() < expiry && response.is_err() {
                    continue;
                }
            }
            // A late acknowledgment cannot reopen the local monotonic authority fence.
            let deadline = if execution_done.is_cancelled() {
                *fence.lock().expect("lease fence")
            } else {
                deadline
            };
            if tokio::time::Instant::now() >= deadline {
                cancel.cancel();
                index_cancel.cancel();
                break;
            }
            match response {
                Ok(Ok(r)) => {
                    let ack = r.into_inner();
                    if ack.decision != p::LeaseDecision::Accepted as i32 {
                        cancel.cancel();
                        index_cancel.cancel();
                        break;
                    }
                    match ack
                        .expires_at
                        .as_ref()
                        .and_then(|t| self.clock.remaining(t).ok())
                    {
                        Some(d) if !d.is_zero() => {
                            *fence.lock().expect("lease fence") = tokio::time::Instant::now() + d
                        }
                        _ => {
                            cancel.cancel();
                            index_cancel.cancel();
                            break;
                        }
                    }
                }
                Ok(Err(e)) if corfedo_runtime::reconnectable(&e) => {}
                _ => {
                    cancel.cancel();
                    index_cancel.cancel();
                    break;
                }
            }
        }
    }
}
