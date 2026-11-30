//! Committed records own cache provenance; paths only locate verified bytes.
use anyhow::{Result, ensure};
use corfedo_model::*;
use corfedo_runtime::durable;
use corfedo_shard::ShardReader;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use std::{os::unix::fs::PermissionsExt, sync::Arc};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheRecord {
    pub reference: ArtifactReference,
    pub file: String,
}

#[derive(Clone)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    pub fn open(root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn recover(&self, max_bytes: u64) -> Result<BTreeMap<ArtifactId, CacheRecord>> {
        let mut records = BTreeMap::new();
        let mut total = 0u64;
        let mut retained = std::collections::BTreeSet::new();
        let paths = std::fs::read_dir(&self.root)?
            .map(|p| p.map(|p| p.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        for path in &paths {
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let result = (|| -> Result<CacheRecord> {
                let record: CacheRecord = serde_json::from_slice(&durable::read(path, 32 * 1024)?)?;
                StorageKey::new(record.file.clone())?;
                ensure!(!record.file.contains('/'), "cache filename");
                ensure!(
                    record.reference.kind() == ArtifactKind::Shard,
                    "unsupported cache artifact kind"
                );
                let artifact = self.root.join(&record.file);
                ensure!(
                    std::fs::symlink_metadata(&artifact)?.is_file(),
                    "cache file type"
                );
                // A record is persisted only after admission, so recovery checks what the
                // commit admitted, without hashing.
                corfedo_shard::inspect_artifact(&artifact, &record.reference)?;
                Ok(record)
            })();
            match result {
                Ok(r)
                    if total.saturating_add(r.reference.size_bytes()) <= max_bytes
                        && !records.contains_key(&r.reference.id()) =>
                {
                    total += r.reference.size_bytes();
                    retained.insert(self.root.join(&r.file));
                    let canonical = self.metadata(&r);
                    if path != &canonical {
                        ensure!(!canonical.exists(), "duplicate cache record");
                        std::fs::rename(path, &canonical)?;
                    }
                    retained.insert(canonical);
                    records.insert(r.reference.id(), r);
                }
                _ => {
                    std::fs::remove_file(path)?;
                }
            }
        }
        for path in paths {
            if !retained.contains(&path) && path.exists() {
                if path.is_dir() {
                    std::fs::remove_dir_all(path)?;
                } else {
                    std::fs::remove_file(path)?;
                }
            }
        }
        durable::sync_dir(&self.root)?;
        Ok(records)
    }

    pub fn verify(&self, r: &CacheRecord) -> Result<()> {
        self.open_verified(r).map(|_| ())
    }

    /// Opens a committed shard.
    pub fn open_verified(&self, r: &CacheRecord) -> Result<Arc<ShardReader>> {
        let path = self.root.join(&r.file);
        ensure!(
            std::fs::symlink_metadata(&path)?.is_file(),
            "cache file type"
        );
        open_verified(&path, &r.reference, ShardReader::open)
    }

    pub fn commit(&self, stage: &Path, reference: ArtifactReference) -> Result<CacheRecord> {
        self.commit_verified(stage, reference)
            .map(|(record, _)| record)
    }

    /// Admits and commits a downloaded shard and returns it open.
    pub fn commit_verified(
        &self,
        stage: &Path,
        reference: ArtifactReference,
    ) -> Result<(CacheRecord, Arc<ShardReader>)> {
        std::fs::File::open(stage)?.sync_all()?;
        std::fs::set_permissions(stage, std::fs::Permissions::from_mode(0o444))?;
        let verified = admit(stage, &reference)?;
        let file = format!("{}.corfedo", uuid::Uuid::new_v4());
        let record = CacheRecord { reference, file };
        let data = self.root.join(&record.file);
        let metadata = self.metadata(&record);
        std::fs::rename(stage, &data)?;
        let committed = (|| -> Result<()> {
            durable::sync_dir(&self.root)?;
            durable::write(&metadata, &serde_json::to_vec(&record)?)
        })();
        if let Err(error) = committed {
            // Failed persistence cannot leave unaccounted data between retries.
            if metadata.exists() {
                durable::remove(&metadata)?;
            }
            durable::remove(&data)?;
            return Err(error);
        }
        Ok((record, verified))
    }

    fn metadata(&self, r: &CacheRecord) -> PathBuf {
        self.root.join(format!("{}.json", r.file))
    }

    pub fn path(&self, r: &CacheRecord) -> PathBuf {
        self.root.join(&r.file)
    }

    pub fn evict(&self, r: &CacheRecord) -> Result<()> {
        self.evict_batch(std::slice::from_ref(r))
    }

    /// Retired filenames belong exclusively to this batch, including on retry.
    /// Persist metadata removal before unlinking data so recovery cannot admit
    /// a partially deleted generation. NotFound is valid after interrupted cleanup.
    pub fn evict_batch(&self, records: &[CacheRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        for record in records {
            remove_if_present(&self.metadata(record))?;
        }
        tracing::debug!(name: "corfedo_cache_eviction_sync", records = records.len(),
            "persisting retired cache metadata removal");
        durable::sync_dir(&self.root)?;
        for record in records {
            remove_if_present(&self.path(record))?;
        }
        durable::sync_dir(&self.root)
    }
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Admits an artifact as a cache commit does.
pub fn verify(path: &Path, r: &ArtifactReference) -> Result<()> {
    admit(path, r).map(|_| ())
}

fn admit(path: &Path, r: &ArtifactReference) -> Result<Arc<ShardReader>> {
    open_verified(path, r, ShardReader::admit)
}

/// Shards are admitted when committed and opened when loaded from a committed record.
fn open_verified(
    path: &Path,
    r: &ArtifactReference,
    shard: fn(&Path, &ArtifactReference) -> Result<ShardReader>,
) -> Result<Arc<ShardReader>> {
    ensure!(
        r.format().get() == corfedo_shard::FORMAT_VERSION,
        "artifact format"
    );
    ensure!(
        r.kind() == ArtifactKind::Shard,
        "unsupported cache artifact kind"
    );
    Ok(Arc::new(shard(path, r)?))
}
