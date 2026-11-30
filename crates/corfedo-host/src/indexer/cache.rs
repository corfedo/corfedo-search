//! Shallow repositories kept between builds, one per tenant repository, under `data_dir/repos`.
//!
//! The cache ID names this cache directory: a new or wiped directory gets a new one. Entries live at
//! `entries/{tenant}/{repository}`; a name with a dot is an entry being created or removed and is deleted at startup.
//! Whole entries are evicted, least recently used first, never one whose lock is held. `purge-position` holds the last
//! applied sequence of the control plane's purge feed.
use anyhow::{Context, Result, ensure};
use corfedo_model::{RepositoryId, TenantId};
use corfedo_runtime::RepositoryCacheConfig;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

const ID_FILE: &str = "cache-id";
const POSITION_FILE: &str = "purge-position";
const ENTRIES: &str = "entries";
/// Modification time of this file inside an entry is the entry's last use.
const USED: &str = "corfedo-used";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct EntryKey {
    pub tenant: TenantId,
    pub repository: RepositoryId,
}

#[derive(Clone, Copy)]
struct Usage {
    bytes: u64,
    used: SystemTime,
}

pub struct RepositoryCache {
    root: PathBuf,
    id: uuid::Uuid,
    config: RepositoryCacheConfig,
    locks: Mutex<HashMap<EntryKey, Arc<tokio::sync::Mutex<()>>>>,
    usage: Mutex<HashMap<EntryKey, Usage>>,
}

/// Exclusive use of one entry; eviction skips it while held.
pub struct EntryLease {
    pub path: PathBuf,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl RepositoryCache {
    /// Opens or creates the cache under `root`. Runs at startup under the indexer's exclusive directory lock, so no Git
    /// process uses an entry: lock files and unfinished entries left by a crash are removed.
    pub fn open(root: PathBuf, config: RepositoryCacheConfig) -> Result<Self> {
        let entries = root.join(ENTRIES);
        std::fs::create_dir_all(&entries)?;
        let id = read_or_create_id(&root)?;
        let mut usage = HashMap::new();
        for tenant in std::fs::read_dir(&entries)? {
            let tenant = tenant?;
            let parsed = tenant
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<uuid::Uuid>().ok());
            let Some(tenant_id) = parsed.and_then(|id| TenantId::try_from(id).ok()) else {
                remove_path(&tenant.path())?;
                continue;
            };
            for repository in std::fs::read_dir(tenant.path())? {
                let repository = repository?;
                let path = repository.path();
                let parsed = repository
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<u64>().ok())
                    .and_then(|n| RepositoryId::new(n).ok());
                let Some(repository_id) = parsed.filter(|_| path.is_dir()) else {
                    remove_path(&path)?;
                    continue;
                };
                remove_lock_files(&path)?;
                usage.insert(
                    EntryKey {
                        tenant: tenant_id,
                        repository: repository_id,
                    },
                    Usage {
                        bytes: directory_bytes(&path)?,
                        used: last_use(&path)?,
                    },
                );
            }
        }
        Ok(Self {
            root,
            id,
            config,
            locks: Default::default(),
            usage: Mutex::new(usage),
        })
    }

    pub fn id(&self) -> uuid::Uuid {
        self.id
    }

    pub fn path(&self, key: EntryKey) -> PathBuf {
        self.root
            .join(ENTRIES)
            .join(key.tenant.as_uuid().to_string())
            .join(key.repository.get().to_string())
    }

    fn lock_of(&self, key: EntryKey) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .expect("cache locks")
            .entry(key)
            .or_default()
            .clone()
    }

    /// Waits for exclusive use of the entry. The entry directory may not exist yet.
    pub async fn lock(&self, key: EntryKey) -> Result<EntryLease> {
        let path = self.path(key);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        Ok(EntryLease {
            _guard: self.lock_of(key).lock_owned().await,
            path,
        })
    }

    /// Marks the entry used now and records its size. Blocking; the caller holds the entry's lease.
    pub fn record(&self, key: EntryKey, lease: &EntryLease) -> Result<()> {
        let marker = lease.path.join(USED);
        std::fs::File::create(&marker)?.set_modified(SystemTime::now())?;
        let usage = Usage {
            bytes: directory_bytes(&lease.path)?,
            used: last_use(&lease.path)?,
        };
        self.usage.lock().expect("cache usage").insert(key, usage);
        Ok(())
    }

    /// Removes idle entries, then least recently used entries until the cache fits its byte budget and the filesystem
    /// keeps its free-space reserve. Entries in use are skipped. Blocking.
    pub fn evict(&self) -> Result<()> {
        let now = SystemTime::now();
        let idle = Duration::from_secs(u64::from(self.config.max_idle_hours) * 3600);
        let mut entries: Vec<(EntryKey, Usage)> = self
            .usage
            .lock()
            .expect("cache usage")
            .iter()
            .map(|(k, u)| (*k, *u))
            .collect();
        entries.sort_by_key(|(_, u)| u.used);
        let mut total: u64 = entries.iter().map(|(_, u)| u.bytes).sum();
        for (key, usage) in entries {
            let expired = now.duration_since(usage.used).is_ok_and(|age| age > idle);
            // Entries are ordered by last use, so once one is neither idle nor needed for space, none after it is.
            if !expired
                && total <= self.config.max_bytes
                && free_bytes(&self.root)? >= self.config.min_free_disk_bytes
            {
                break;
            }
            if self.remove(key)? {
                total = total.saturating_sub(usage.bytes);
            }
        }
        Ok(())
    }

    /// Removes one entry unless it is in use. Returns whether it was removed.
    fn remove(&self, key: EntryKey) -> Result<bool> {
        let Ok(_guard) = self.lock_of(key).try_lock_owned() else {
            return Ok(false);
        };
        self.delete(key)?;
        tracing::info!(name: "corfedo_repository_cache_evicted", tenant = %key.tenant.as_uuid(), repository = key.repository.get(), "repository cache entry evicted");
        Ok(true)
    }

    /// Deletes an entry. Blocking; the caller holds the entry's lock.
    fn delete(&self, key: EntryKey) -> Result<()> {
        let path = self.path(key);
        if path.exists() {
            // A crash during deletion leaves a dotted name that startup removes.
            let doomed = path.with_file_name(format!(
                "{}.evicted-{}",
                key.repository.get(),
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::rename(&path, &doomed)?;
            std::fs::remove_dir_all(&doomed)?;
        }
        self.usage.lock().expect("cache usage").remove(&key);
        Ok(())
    }

    /// Deletes one repository's entry, or every entry of the tenant when `repository` is absent, waiting for entries in
    /// use. Deleting an absent entry succeeds.
    pub async fn purge(
        self: &Arc<Self>,
        tenant: TenantId,
        repository: Option<RepositoryId>,
    ) -> Result<()> {
        let keys = match repository {
            Some(repository) => vec![EntryKey { tenant, repository }],
            None => self.keys(Some(tenant))?,
        };
        self.delete_waiting(keys).await
    }

    /// Deletes every entry, waiting for entries in use. The cache ID stays.
    pub async fn wipe(self: &Arc<Self>) -> Result<()> {
        let keys = self.keys(None)?;
        self.delete_waiting(keys).await
    }

    async fn delete_waiting(self: &Arc<Self>, keys: Vec<EntryKey>) -> Result<()> {
        for key in keys {
            let guard = self.lock_of(key).lock_owned().await;
            let cache = self.clone();
            tokio::task::spawn_blocking(move || {
                let _guard = guard;
                cache.delete(key)
            })
            .await??;
            tracing::info!(name: "corfedo_repository_cache_purged", tenant = %key.tenant.as_uuid(), repository = key.repository.get(), "repository cache entry purged");
        }
        Ok(())
    }

    /// Entries on disk and entries recorded in use, of one tenant or of all. Blocking, but reads directories only.
    fn keys(&self, tenant: Option<TenantId>) -> Result<Vec<EntryKey>> {
        let mut keys: std::collections::BTreeSet<(uuid::Uuid, u64)> = self
            .usage
            .lock()
            .expect("cache usage")
            .keys()
            .chain(self.locks.lock().expect("cache locks").keys())
            .filter(|k| tenant.is_none_or(|t| k.tenant == t))
            .map(|k| (k.tenant.as_uuid(), k.repository.get()))
            .collect();
        let tenants = match tenant {
            Some(tenant) => vec![tenant],
            None => std::fs::read_dir(self.root.join(ENTRIES))?
                .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<uuid::Uuid>().ok())
                .filter_map(|id| TenantId::try_from(id).ok())
                .collect(),
        };
        for tenant in tenants {
            let directory = self.root.join(ENTRIES).join(tenant.as_uuid().to_string());
            let entries = match std::fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                if let Some(repository) = entry?
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<u64>().ok())
                {
                    keys.insert((tenant.as_uuid(), repository));
                }
            }
        }
        Ok(keys
            .into_iter()
            .filter_map(|(tenant, repository)| {
                Some(EntryKey {
                    tenant: TenantId::try_from(tenant).ok()?,
                    repository: RepositoryId::new(repository).ok()?,
                })
            })
            .collect())
    }

    /// The last applied purge feed sequence; absent for a new cache.
    pub fn purge_position(&self) -> Result<Option<u64>> {
        match std::fs::read_to_string(self.root.join(POSITION_FILE)) {
            Ok(text) => Ok(Some(text.trim().parse().context("purge position")?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn store_purge_position(&self, sequence: u64) -> Result<()> {
        write_atomic(&self.root, POSITION_FILE, &sequence.to_string())
    }

    /// Bytes held by all entries as last recorded.
    pub fn bytes(&self) -> u64 {
        self.usage
            .lock()
            .expect("cache usage")
            .values()
            .map(|u| u.bytes)
            .sum()
    }
}

fn read_or_create_id(root: &Path) -> Result<uuid::Uuid> {
    let path = root.join(ID_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => text.trim().parse().context("repository cache ID"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let id = uuid::Uuid::new_v4();
            write_atomic(root, ID_FILE, &id.to_string())?;
            Ok(id)
        }
        Err(error) => Err(error.into()),
    }
}

fn write_atomic(root: &Path, name: &str, text: &str) -> Result<()> {
    let staged = root.join(format!("{name}.new"));
    std::fs::write(&staged, text)?;
    std::fs::File::open(&staged)?.sync_all()?;
    std::fs::rename(&staged, root.join(name))?;
    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Removes Git lock files, which only a killed Git process leaves behind.
fn remove_lock_files(path: &Path) -> Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            remove_lock_files(&entry.path())?;
        } else if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".lock"))
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn directory_bytes(path: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        total += if kind.is_dir() {
            directory_bytes(&entry.path())?
        } else {
            entry.metadata()?.len()
        };
    }
    Ok(total)
}

fn last_use(path: &Path) -> Result<SystemTime> {
    let marker = path.join(USED);
    Ok(std::fs::metadata(if marker.exists() { &marker } else { path })?.modified()?)
}

fn free_bytes(path: &Path) -> Result<u64> {
    let stat = nix::sys::statvfs::statvfs(path)?;
    // The block count is 32 bits on macOS and 64 bits on Linux.
    #[allow(clippy::useless_conversion)]
    let blocks = u64::from(stat.blocks_available());
    let free = blocks.checked_mul(stat.fragment_size());
    ensure!(free.is_some(), "free disk space");
    Ok(free.unwrap_or_default())
}
