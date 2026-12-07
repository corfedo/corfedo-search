use anyhow::{Context, Result, ensure};
use std::{net::SocketAddr, path::PathBuf, time::Duration};

mod environment;
pub use environment::{data_dir, process_variables};

#[derive(Clone)]
pub struct CommonConfig {
    pub platform_endpoint: String,
    /// The node's X.509-SVID `spiffe://<trust domain>/engine/<role>/<node ID>` and its key. The node ID, role and
    /// trust domain come from the certificate.
    pub identity: IdentityConfig,
    /// PEM CA bundle that peer certificates must chain to.
    pub trust_bundle: PathBuf,
    /// SPIFFE IDs accepted as Control's server identity.
    pub control_ids: Vec<String>,
    /// Failure domain reported at registration; Control spreads replicas across zones.
    pub zone: Option<String>,
    pub data_dir: PathBuf,
    pub heartbeat_ms: u32,
    pub rpc_timeout_ms: u32,
    pub retry_ms: u32,
    pub shutdown_ms: u32,
    pub storage: Vec<StorageConfig>,
}

#[derive(Clone)]
pub enum StorageConfig {
    Local {
        backend: String,
        root: PathBuf,
    },
    /// A bucket with an optional key prefix. Without `endpoint` the AWS endpoint of `region` is used; without
    /// `credentials_file` credentials come from the default AWS credential chain (environment, web identity, container and
    /// instance metadata).
    S3 {
        backend: String,
        bucket: String,
        prefix: String,
        region: String,
        endpoint: Option<String>,
        force_path_style: bool,
        credentials_file: Option<PathBuf>,
    },
}

impl StorageConfig {
    pub fn backend(&self) -> &str {
        match self {
            Self::Local { backend, .. } | Self::S3 { backend, .. } => backend,
        }
    }
}

/// Files of the node's workload identity.
#[derive(Clone)]
pub struct IdentityConfig {
    pub certificate: PathBuf,
    pub key: PathBuf,
}

impl CommonConfig {
    pub fn validate(&self) -> Result<()> {
        https_endpoint(&self.platform_endpoint).context("CORFEDO_PLATFORM_ENDPOINT")?;
        for (variable, path) in [
            ("CORFEDO_IDENTITY_CERTIFICATE", &self.identity.certificate),
            ("CORFEDO_IDENTITY_KEY", &self.identity.key),
            ("CORFEDO_TRUST_BUNDLE", &self.trust_bundle),
            ("CORFEDO_DATA_DIR", &self.data_dir),
        ] {
            ensure!(path.is_absolute(), "{variable}: the path must be absolute");
        }
        spiffe_ids("CORFEDO_CONTROL_IDS", &self.control_ids)?;
        if let Some(zone) = &self.zone {
            ensure!(
                !zone.is_empty() && zone.len() <= 64 && !zone.chars().any(char::is_control),
                "CORFEDO_ZONE: must be 1 to 64 characters without control characters"
            );
        }
        interval(self.heartbeat_ms).context("CORFEDO_HEARTBEAT_MS")?;
        interval(self.retry_ms).context("CORFEDO_RETRY_MS")?;
        interval(self.rpc_timeout_ms).context("CORFEDO_RPC_TIMEOUT_MS")?;
        ensure!(
            (100..=300_000).contains(&self.shutdown_ms),
            "CORFEDO_SHUTDOWN_MS: must be 100..300000 ms"
        );
        const BACKENDS: &str = "CORFEDO_STORAGE_BACKENDS";
        ensure!(
            !self.storage.is_empty() && self.storage.len() <= 16,
            "{BACKENDS}: must list 1 to 16 backends"
        );
        let mut names = std::collections::BTreeSet::new();
        for s in &self.storage {
            let backend = s.backend();
            corfedo_storage::validate_backend(backend)
                .with_context(|| format!("{BACKENDS}: {backend:?}"))?;
            ensure!(
                names.insert(backend),
                "{BACKENDS}: {backend} is listed twice"
            );
            let variable = |setting| environment::storage_variable(backend, setting);
            match s {
                StorageConfig::Local { root, .. } => {
                    ensure!(
                        root.is_absolute(),
                        "{}: the path must be absolute",
                        variable("ROOT")
                    )
                }
                StorageConfig::S3 {
                    region,
                    endpoint: ep,
                    credentials_file,
                    bucket,
                    prefix,
                    ..
                } => {
                    ensure!(
                        cfg!(feature = "s3"),
                        "{}: this executable is built without S3 storage",
                        variable("KIND")
                    );
                    if let Some(ep) = ep {
                        endpoint(ep).with_context(|| variable("ENDPOINT"))?;
                    }
                    ensure!(
                        !region.is_empty() && region.len() <= 64,
                        "{}: must be 1 to 64 characters",
                        variable("REGION")
                    );
                    ensure!(
                        credentials_file.as_ref().is_none_or(|f| f.is_absolute()),
                        "{}: the path must be absolute",
                        variable("CREDENTIALS_FILE")
                    );
                    ensure!(
                        prefix.is_empty()
                            || prefix.len() <= 512
                                && corfedo_model::StorageKey::new(prefix.clone()).is_ok(),
                        "{}: must be a storage key of at most 512 bytes",
                        variable("PREFIX")
                    );
                    ensure!(
                        (3..=63).contains(&bucket.len())
                            && bucket.bytes().all(|b| b.is_ascii_lowercase()
                                || b.is_ascii_digit()
                                || b".-".contains(&b)),
                        "{}: must be 3 to 63 lower-case letters, digits, `.` and `-`",
                        variable("BUCKET")
                    );
                }
            }
        }
        Ok(())
    }

    /// The files of the identity and the trust bundle.
    pub fn identity_files(&self) -> crate::identity::IdentityFiles {
        crate::identity::IdentityFiles {
            certificate: self.identity.certificate.clone(),
            key: self.identity.key.clone(),
            trust_bundle: self.trust_bundle.clone(),
        }
    }

    /// Checks that every configured peer ID is in the certificate's trust domain.
    pub fn validate_trust_domain(&self, trust_domain: &str) -> Result<()> {
        same_trust_domain("CORFEDO_CONTROL_IDS", &self.control_ids, trust_domain)
    }

    /// A new process incarnation of the node the workload certificate names, which must be a `role` node.
    pub fn node_identity(
        &self,
        role: crate::identity::EngineRole,
    ) -> Result<corfedo_model::NodeIdentity> {
        let file = std::fs::read(&self.identity.certificate)
            .with_context(|| format!("reading {}", self.identity.certificate.display()))?;
        let leaf = rustls::pki_types::pem::PemObject::pem_slice_iter(&file)
            .next()
            .context("the workload certificate file holds no certificate")?
            .map(|der: rustls::pki_types::CertificateDer<'static>| der)
            .context("invalid workload certificate PEM")?;
        let leaf = crate::identity::check_leaf(&leaf)?;
        let (named, node) = leaf
            .id
            .engine_node()
            .context("the workload certificate does not name an engine node")?;
        ensure!(
            named == role,
            "the workload certificate names an engine {} node",
            named.segment()
        );
        Ok(corfedo_model::NodeIdentity {
            id: corfedo_model::NodeId::new(node.into())?,
            incarnation: uuid::Uuid::new_v4().to_string().parse()?,
        })
    }
}

fn spiffe_ids(name: &str, ids: &[String]) -> Result<()> {
    ensure!(
        (1..=64).contains(&ids.len()),
        "{name}: must list 1 to 64 SPIFFE IDs"
    );
    for id in ids {
        crate::identity::SpiffeId::parse(id).with_context(|| format!("{name}: {id}"))?;
    }
    Ok(())
}

fn same_trust_domain(name: &str, ids: &[String], trust_domain: &str) -> Result<()> {
    for id in ids {
        ensure!(
            crate::identity::SpiffeId::parse(id)?.trust_domain == trust_domain,
            "{name}: {id} is outside the trust domain {trust_domain} of the workload certificate"
        );
    }
    Ok(())
}

#[derive(Clone)]
pub struct SearchConfig {
    pub common: CommonConfig,
    pub listen: SocketAddr,
    /// Endpoint Gateways dial; it reaches `listen`. Gateways check the node's SPIFFE ID, not this host name.
    pub advertised_endpoint: String,
    /// SPIFFE IDs accepted as callers of the search listener.
    pub gateway_ids: Vec<String>,
    pub loads: usize,
    pub transfer_bytes: u64,
    pub max_memory_bytes: u64,
    /// Runtime/query/allocator allowance; defaults to one third of max_memory_bytes.
    pub memory_headroom_bytes: Option<u64>,
    pub max_disk_bytes: u64,
    pub max_assignments: usize,
    pub compute_slots: usize,
    pub compute_queue: usize,
    /// Threads one search may scan on, including its request thread; defaults to 8.
    pub query_threads: Option<usize>,
    /// Extra search workers one tenant's requests hold together; defaults to a quarter of
    /// the compute slots (at least one).
    pub tenant_workers: Option<usize>,
    pub eviction_grace_ms: u32,
    pub compaction_ms: u32,
}

impl SearchConfig {
    pub fn memory_headroom(&self) -> u64 {
        self.memory_headroom_bytes
            .unwrap_or(self.max_memory_bytes / 3)
    }

    /// The overlap pool: memory superindex compactions use beside managed memory, 1/10 of
    /// `max_memory_bytes`. It holds a compaction's scratch and new segments while they are
    /// prepared, and the segments a compaction replaced while old snapshots hold them. Loads never
    /// use it, so a node whose loads fill managed memory can still compact.
    pub fn overlap_pool(&self) -> u64 {
        self.max_memory_bytes / 10
    }

    /// The memory loads may use, which the node registers: `max_memory_bytes` less the
    /// headroom and the overlap pool.
    pub fn managed_memory_bytes(&self) -> u64 {
        self.max_memory_bytes
            .saturating_sub(self.memory_headroom())
            .saturating_sub(self.overlap_pool())
    }

    /// The ranking slots: the slots the module ranking rounds (`ModuleStatistics`, `RankModules`)
    /// run on, apart from the compute slots. One per 8 compute slots, at least one; no setting
    /// changes it. As many ranking calls wait for a ranking slot as `compute_queue` lets compute
    /// calls wait for a compute slot.
    pub fn ranking_slots(&self) -> usize {
        (self.compute_slots / 8).max(1)
    }

    pub fn validate(&self) -> Result<()> {
        self.common.validate()?;
        https_endpoint(&self.advertised_endpoint).context("CORFEDO_ADVERTISED_ENDPOINT")?;
        spiffe_ids("CORFEDO_GATEWAY_IDS", &self.gateway_ids)?;
        ensure!(
            (1..=64).contains(&self.loads),
            "CORFEDO_LOADS: must be 1..64"
        );
        ensure!(
            (1..=256).contains(&self.compute_slots),
            "CORFEDO_COMPUTE_SLOTS: must be 1..256"
        );
        ensure!(
            self.compute_queue <= 4096,
            "CORFEDO_COMPUTE_QUEUE: must be at most 4096"
        );
        ensure!(
            self.query_threads.is_none_or(|n| (1..=256).contains(&n)),
            "CORFEDO_QUERY_THREADS: must be 1..256"
        );
        ensure!(
            self.tenant_workers.is_none_or(|n| n <= 256),
            "CORFEDO_TENANT_WORKERS: must be at most 256"
        );
        ensure!(
            (1..=corfedo_model::MAX_NODE_ASSIGNMENTS).contains(&self.max_assignments),
            "CORFEDO_MAX_ASSIGNMENTS: must be 1..{}",
            corfedo_model::MAX_NODE_ASSIGNMENTS
        );
        ensure!(
            (1..=4 * 1024 * 1024 * 1024).contains(&self.transfer_bytes),
            "CORFEDO_TRANSFER_BYTES: must be 1..4294967296"
        );
        ensure!(
            self.max_memory_bytes >= self.transfer_bytes,
            "CORFEDO_MAX_MEMORY_BYTES: must be at least CORFEDO_TRANSFER_BYTES"
        );
        ensure!(
            self.managed_memory_bytes() > 0,
            "CORFEDO_MEMORY_HEADROOM_BYTES: leaves loads no memory within CORFEDO_MAX_MEMORY_BYTES"
        );
        ensure!(
            self.max_disk_bytes >= self.transfer_bytes,
            "CORFEDO_MAX_DISK_BYTES: must be at least CORFEDO_TRANSFER_BYTES"
        );
        ensure!(
            self.eviction_grace_ms <= 300_000,
            "CORFEDO_EVICTION_GRACE_MS: must be at most 300000 ms"
        );
        interval(self.compaction_ms).context("CORFEDO_COMPACTION_MS")?;
        Ok(())
    }
}

impl SearchConfig {
    pub fn validate_trust_domain(&self, trust_domain: &str) -> Result<()> {
        self.common.validate_trust_domain(trust_domain)?;
        same_trust_domain("CORFEDO_GATEWAY_IDS", &self.gateway_ids, trust_domain)
    }
}

#[derive(Clone)]
pub struct IndexerConfig {
    pub common: CommonConfig,
    pub slots: u32,
    pub max_build_memory_bytes: u64,
    pub renewal_ms: u32,
    pub git_timeout_ms: u32,
    /// Optional PEM roots for private Git HTTPS endpoints.
    pub git_ca_bundle: Option<PathBuf>,
    pub max_pending_results: usize,
    /// Kept shallow repositories under `data_dir/repos`. Absent: every build fetches into an empty repository.
    pub repository_cache: Option<RepositoryCacheConfig>,
}

/// Limits of the indexer's repository cache; whole entries are evicted, least recently used first.
#[derive(Clone)]
pub struct RepositoryCacheConfig {
    /// Upper bound of the bytes held by all entries.
    pub max_bytes: u64,
    /// Free bytes kept on the cache's filesystem.
    pub min_free_disk_bytes: u64,
    /// Entries unused for longer are removed.
    pub max_idle_hours: u32,
}

impl RepositoryCacheConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.max_bytes >= 64 * 1024 * 1024,
            "CORFEDO_REPOSITORY_CACHE_MAX_BYTES: must be at least 67108864"
        );
        ensure!(
            (1..=8760).contains(&self.max_idle_hours),
            "CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS: must be 1..8760"
        );
        Ok(())
    }
}

impl IndexerConfig {
    pub fn validate(&self) -> Result<()> {
        self.common.validate()?;
        ensure!(
            (1..=64).contains(&self.slots),
            "CORFEDO_SLOTS: must be 1..64"
        );
        ensure!(
            self.max_build_memory_bytes >= 256 * 1024 * 1024,
            "CORFEDO_MAX_BUILD_MEMORY_BYTES: must be at least 268435456"
        );
        interval(self.renewal_ms).context("CORFEDO_RENEWAL_MS")?;
        ensure!(
            (100..=3_600_000).contains(&self.git_timeout_ms),
            "CORFEDO_GIT_TIMEOUT_MS: must be 100..3600000 ms"
        );
        if let Some(ca) = &self.git_ca_bundle {
            ensure!(
                ca.is_absolute() && ca.is_file(),
                "CORFEDO_GIT_CA_BUNDLE: must be the absolute path of a file"
            );
        }
        ensure!(
            (self.slots as usize..=100_000).contains(&self.max_pending_results),
            "CORFEDO_MAX_PENDING_RESULTS: must be CORFEDO_SLOTS..100000"
        );
        if let Some(cache) = &self.repository_cache {
            cache.validate()?;
        }
        Ok(())
    }
}

pub fn interval(ms: u32) -> Result<Duration> {
    ensure!((10..=60_000).contains(&ms), "interval must be 10..60000 ms");
    Ok(Duration::from_millis(ms.into()))
}

pub fn endpoint(value: &str) -> Result<()> {
    let url = url::Url::parse(value)?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "endpoint credentials/query forbidden"
    );
    let local = url.host_str().is_some_and(|h| {
        h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
    });
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "plaintext endpoints must be loopback"
    );
    Ok(())
}

/// An endpoint reached only over TLS: the platform and the search listener.
pub fn https_endpoint(value: &str) -> Result<()> {
    endpoint(value)?;
    ensure!(
        url::Url::parse(value)?.scheme() == "https",
        "endpoint must use https"
    );
    Ok(())
}
