//! Repository cache purges: the indexer follows the platform's purge feed and removes the cache entries it names.
use super::{Indexer, cache};
use anyhow::{Result, ensure};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::{ProcessState, interval};
use std::sync::{Arc, atomic::Ordering};

/// Purge feed entries requested per call.
const PURGE_PAGE: u32 = 256;

impl Indexer {
    /// Polls the purge feed on the heartbeat interval while registered, also while all slots are busy or the indexer is
    /// draining. A reconnectable failure is retried on the next interval.
    /// The run loop aborts it at shutdown; positions are stored only after their entries are deleted.
    pub(super) async fn purge_until(
        self: Arc<Self>,
        cache: Arc<cache::RepositoryCache>,
    ) -> Result<()> {
        loop {
            tokio::time::sleep(interval(self.heartbeat_ms.load(Ordering::Relaxed))?).await;
            if !matches!(self.phase(), ProcessState::Running | ProcessState::Draining) {
                continue;
            }
            match self.purge(&cache).await {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<tonic::Status>()
                        .is_some_and(corfedo_runtime::reconnectable) =>
                {
                    tracing::warn!(name: "corfedo_cache_purge_unavailable", error = %error, "cache purge feed unavailable; retrying");
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Applies the purge feed after the stored position, page by page. A new cache starts at the feed's end; an expired
    /// position wipes every entry.
    async fn purge(&self, cache: &Arc<cache::RepositoryCache>) -> Result<()> {
        loop {
            let after = {
                let cache = cache.clone();
                tokio::task::spawn_blocking(move || cache.purge_position()).await??
            };
            let response = self
                .platform
                .builds()
                .list_cache_purges(self.platform.request(p::ListCachePurgesRequest {
                    node: Some((&self.identity).into()),
                    after_sequence: after,
                    page_size: PURGE_PAGE,
                }))
                .await?
                .into_inner();
            let position = match after {
                None => response.latest_sequence,
                Some(_) if response.position_expired => {
                    tracing::warn!(name: "corfedo_repository_cache_wiped", "purge position expired; wiping the repository cache");
                    cache.wipe().await?;
                    response.latest_sequence
                }
                Some(mut position) => {
                    ensure!(
                        response.purges.len() <= PURGE_PAGE as usize
                            && (!response.more || !response.purges.is_empty()),
                        "purge page"
                    );
                    for purge in &response.purges {
                        ensure!(purge.sequence > position, "purge feed order");
                        let tenant = TenantId::try_from(uuid_from_bytes(&purge.tenant_id)?)?;
                        let repository = purge.repository_id.map(RepositoryId::new).transpose()?;
                        cache.purge(tenant, repository).await?;
                        position = purge.sequence;
                    }
                    position
                }
            };
            if after != Some(position) {
                let cache = cache.clone();
                tokio::task::spawn_blocking(move || cache.store_purge_position(position)).await??;
            }
            if after.is_none() || response.position_expired || !response.more {
                return Ok(());
            }
        }
    }
}
