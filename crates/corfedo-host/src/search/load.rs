//! One load attempt, run off the scheduler: each artifact is taken from the verified cache or
//! downloaded and committed to it, then a shard is prepared or a module index rebuilt. Cache
//! entries that no task references are evicted after their grace period.
use super::load_error::LoadFailure;
use super::{Key, Node, Task, cache, modules};
use anyhow::{Context, Result, ensure};
use corfedo_model::*;
use corfedo_search::registry::PreparedShard;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// A blocking cache result carries its peak charge even if its receiver is cancelled.
struct PendingArtifact {
    record: Arc<cache::CacheRecord>,
    verified: Option<Arc<corfedo_shard::ShardReader>>,
    _memory: Arc<MemoryCharge>,
}

pub(super) struct Prepared {
    pub(super) data: Data,
}

pub(super) enum Data {
    /// A prepared shard and, for a partition 0, its module share.
    Shard(Box<PreparedShard>, Option<Arc<modules::ModuleShare>>),
    Modules(Box<modules::Rebuilt>),
}

const EVICTION_BATCH_SIZE: usize = 32;

impl Node {
    /// Returns the verified cached artifact, downloading and committing it when absent.
    async fn fetch(
        self: &Arc<Self>,
        task: &Task,
        reference: &ArtifactReference,
        memory: &Arc<MemoryCharge>,
    ) -> Result<PendingArtifact> {
        let this = self.clone();
        let expected = reference.clone();
        let cached = tokio::task::spawn_blocking(move || {
            this.state
                .lock()
                .expect("node state")
                .cache
                .get(&expected.id())
                .filter(|r| r.reference == expected)
                .cloned()
        })
        .await?;
        Ok(if let Some(r) = cached {
            PendingArtifact {
                record: r,
                verified: None,
                _memory: memory.clone(),
            }
        } else {
            let root = self.cache.root().to_owned();
            let dir = tokio::task::spawn_blocking(move || tempfile::tempdir_in(root)).await??;
            let stage = dir.path().join("download");
            // Storage owns any blocking transfer until it completes; cancellation fences commit/publication.
            let transfer = self.stores[reference.location().backend()]
                .download_cancellable(reference, &stage, task.cancel.clone())
                .await;
            if transfer.is_err() || task.cancel.is_cancelled() {
                tokio::task::spawn_blocking(move || dir.close()).await??;
                transfer?;
                anyhow::bail!("load cancelled");
            }
            let cache = self.cache.clone();
            let reference = reference.clone();
            let this = self.clone();
            let revision = task.revision;
            let memory = memory.clone();
            tokio::task::spawn_blocking(move || {
                // This owner survives cancellation of the awaiting future.
                let _memory = memory;
                let _dir = dir;
                let (record, verified) = cache
                    .commit_verified(&stage, reference)
                    .context(LoadFailure::Artifact)?;
                let verified = Some(verified);
                let record = Arc::new(record);
                let mut state = this.state.lock().expect("node state");
                let id = record.reference.id();
                if let Some(old) = state.cache.insert(id, record.clone())
                    && old.file != record.file
                {
                    state.retired_cache.insert(old.file.clone(), old);
                }
                if !state
                    .tasks
                    .values()
                    .any(|t| t.references.contains(&record.reference))
                {
                    state.evictions.insert(
                        id,
                        (
                            revision,
                            tokio::time::Instant::now()
                                + Duration::from_millis(this.config.eviction_grace_ms.into()),
                        ),
                    );
                }
                Ok::<_, anyhow::Error>(PendingArtifact {
                    record,
                    verified,
                    _memory,
                })
            })
            .await??
        })
    }

    pub(super) async fn load(
        self: &Arc<Self>,
        task: &Task,
        memory: Arc<MemoryCharge>,
    ) -> Result<Prepared> {
        let mut records = BTreeMap::new();
        for reference in &task.references {
            ensure!(!task.cancel.is_cancelled(), "load cancelled");
            records.insert(reference.id(), self.fetch(task, reference, &memory).await?);
        }
        let task = task.clone();
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            // Release subordinate peak owners while the enclosing charge remains held.
            let mut records: BTreeMap<_, _> = records
                .into_iter()
                .map(|(id, p)| (id, (p.record, p.verified)))
                .collect();
            let mut memory =
                Arc::try_unwrap(memory).map_err(|_| anyhow::anyhow!("load memory still shared"))?;
            ensure!(!task.cancel.is_cancelled(), "load cancelled");
            let data = match task.key.clone() {
                Key::Shard(_) => {
                    let (record, verified) = records.pop_first().expect("shard record").1;
                    let reader = match verified {
                        Some(reader) => reader,
                        None => this
                            .cache
                            .open_verified(&record)
                            .context(LoadFailure::Artifact)?,
                    };
                    let reader = Arc::try_unwrap(reader)
                        .map_err(|_| anyhow::anyhow!("unpublished reader shared"))?;
                    tracing::debug!(name: "corfedo_shard_verified", artifact = %reader.reference().id(),
                        "shard verified before segment preparation");
                    // A partition 0 keeps its module share charged; the reader and segment take
                    // their charges from the rest.
                    let share = modules::module_share(&reader, &mut memory)?;
                    let prepared = PreparedShard::with_memory_charge(reader, memory)?;
                    ensure!(!task.cancel.is_cancelled(), "load cancelled");
                    Data::Shard(Box::new(prepared), share)
                }
                Key::Modules(tenant) => Data::Modules(this.rebuild_modules(&task, tenant, memory)?),
            };
            Ok(Prepared { data })
        })
        .await?
    }

    pub(super) fn evict(&self) -> Result<()> {
        let records: Vec<_> = {
            let mut s = self.state.lock().expect("node state");
            let now = tokio::time::Instant::now();
            let ids: Vec<_> = s
                .evictions
                .iter()
                .filter(|(_, (_, at))| *at <= now)
                .take(EVICTION_BATCH_SIZE.saturating_sub(s.retired_cache.len()))
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                // Reassignment before detachment wins. After detachment, loads
                // must commit a fresh UUID filename, never reuse the retired path.
                if !s
                    .tasks
                    .values()
                    .any(|t| t.references.iter().any(|a| a.id() == id))
                    && let Some(record) = s.cache.remove(&id)
                {
                    s.retired_cache.insert(record.file.clone(), record);
                }
                s.evictions.remove(&id);
            }
            s.retired_cache
                .values()
                // Cached load preparations hold leases until bytes are opened.
                .filter(|r| Arc::strong_count(r) == 1)
                .take(EVICTION_BATCH_SIZE)
                .map(|r| r.as_ref().clone())
                .collect()
        };
        // Disk I/O and durability barriers must not hold the serving-state mutex.
        // Retaining the batch in State keeps failed/interrupted cleanup charged.
        if let Err(error) = self.cache.evict_batch(&records) {
            tracing::warn!(name: "corfedo_cache_eviction_retry", records = records.len(), error = %error,
                "cache eviction will retry");
            return Ok(());
        }
        let mut s = self.state.lock().expect("node state");
        for record in records {
            s.retired_cache.remove(&record.file);
        }
        Ok(())
    }
}
