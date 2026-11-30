//! Role configuration from `CORFEDO_*` environment variables.
//!
//! A setting's variable is `CORFEDO_` and the setting's name in upper snake case. A variable with an empty value
//! counts as not set. Every `CORFEDO_*` variable must be one the role reads.
use super::{
    CommonConfig, IdentityConfig, IndexerConfig, RepositoryCacheConfig, SearchConfig, StorageConfig,
};
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    net::SocketAddr,
    path::PathBuf,
    str::FromStr,
};

const PREFIX: &str = "CORFEDO_";

/// Settings of a `local` storage backend, after its `KIND`.
const LOCAL_SETTINGS: [&str; 1] = ["ROOT"];
/// Settings of an `s3` storage backend, after its `KIND`.
const S3_SETTINGS: [&str; 6] = [
    "BUCKET",
    "PREFIX",
    "REGION",
    "ENDPOINT",
    "FORCE_PATH_STYLE",
    "CREDENTIALS_FILE",
];
const REPOSITORY_CACHE_SETTINGS: [&str; 3] = [
    "REPOSITORY_CACHE_MAX_BYTES",
    "REPOSITORY_CACHE_MIN_FREE_DISK_BYTES",
    "REPOSITORY_CACHE_MAX_IDLE_HOURS",
];

/// The `CORFEDO_*` variables of the process. Other variables are left out, so their values need not be UTF-8.
pub fn process_variables() -> Result<Vec<(String, String)>> {
    std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.to_string_lossy().into_owned();
            name.starts_with(PREFIX).then(|| {
                value
                    .into_string()
                    .map(|value| (name.clone(), value))
                    .map_err(|_| anyhow!("{name} is not valid UTF-8"))
            })
        })
        .collect()
}

/// The runtime directory of either role, where `ready` finds the readiness the role process publishes.
pub fn data_dir(variables: impl IntoIterator<Item = (String, String)>) -> Result<PathBuf> {
    Variables::new(variables)
        .text("DATA_DIR")
        .map(PathBuf::from)
        .context("missing required variable: CORFEDO_DATA_DIR")
}

impl SearchConfig {
    /// The search node configuration `variables` describe. Values are checked by [`SearchConfig::validate`].
    pub fn from_environment(variables: impl IntoIterator<Item = (String, String)>) -> Result<Self> {
        let mut env = Variables::new(variables);
        let config = search(&mut env);
        env.finish(config)
    }
}

impl IndexerConfig {
    /// The indexer configuration `variables` describe. Values are checked by [`IndexerConfig::validate`].
    pub fn from_environment(variables: impl IntoIterator<Item = (String, String)>) -> Result<Self> {
        let mut env = Variables::new(variables);
        let config = indexer(&mut env);
        env.finish(config)
    }
}

// Each function reads all its settings before it builds the configuration, so that one start reports every problem.

fn common(env: &mut Variables) -> Option<CommonConfig> {
    let platform_endpoint = env.required("PLATFORM_ENDPOINT");
    let certificate = env.required("IDENTITY_CERTIFICATE");
    let key = env.required("IDENTITY_KEY");
    let trust_bundle = env.required("TRUST_BUNDLE");
    let control_ids = env.list("CONTROL_IDS");
    let zone = env.optional("ZONE");
    let data_dir = env.required("DATA_DIR");
    let heartbeat_ms = env.or("HEARTBEAT_MS", 1000);
    let rpc_timeout_ms = env.or("RPC_TIMEOUT_MS", 15_000);
    let retry_ms = env.or("RETRY_MS", 1000);
    let shutdown_ms = env.or("SHUTDOWN_MS", 10_000);
    let storage = storage(env);
    Some(CommonConfig {
        platform_endpoint: platform_endpoint?,
        identity: IdentityConfig {
            certificate: certificate?,
            key: key?,
        },
        trust_bundle: trust_bundle?,
        control_ids: control_ids?,
        zone,
        data_dir: data_dir?,
        heartbeat_ms,
        rpc_timeout_ms,
        retry_ms,
        shutdown_ms,
        storage: storage?,
    })
}

fn search(env: &mut Variables) -> Option<SearchConfig> {
    let common = common(env);
    let listen = env.or("LISTEN", SocketAddr::from(([0, 0, 0, 0], 8443)));
    let advertised_endpoint = env.required("ADVERTISED_ENDPOINT");
    let gateway_ids = env.list("GATEWAY_IDS");
    let loads = env.required("LOADS");
    let transfer_bytes = env.required("TRANSFER_BYTES");
    let max_memory_bytes = env.required("MAX_MEMORY_BYTES");
    let memory_headroom_bytes = env.optional("MEMORY_HEADROOM_BYTES");
    let max_disk_bytes = env.required("MAX_DISK_BYTES");
    let max_assignments = env.required("MAX_ASSIGNMENTS");
    let compute_slots = env.required("COMPUTE_SLOTS");
    let compute_queue = env.or("COMPUTE_QUEUE", 8);
    let query_threads = env.optional("QUERY_THREADS");
    let tenant_workers = env.optional("TENANT_WORKERS");
    let eviction_grace_ms = env.or("EVICTION_GRACE_MS", 1000);
    let compaction_ms = env.or("COMPACTION_MS", 1000);
    Some(SearchConfig {
        common: common?,
        listen,
        advertised_endpoint: advertised_endpoint?,
        gateway_ids: gateway_ids?,
        loads: loads?,
        transfer_bytes: transfer_bytes?,
        max_memory_bytes: max_memory_bytes?,
        memory_headroom_bytes,
        max_disk_bytes: max_disk_bytes?,
        max_assignments: max_assignments?,
        compute_slots: compute_slots?,
        compute_queue,
        query_threads,
        tenant_workers,
        eviction_grace_ms,
        compaction_ms,
    })
}

fn indexer(env: &mut Variables) -> Option<IndexerConfig> {
    let common = common(env);
    let slots = env.required("SLOTS");
    let max_build_memory_bytes = env.required("MAX_BUILD_MEMORY_BYTES");
    let renewal_ms = env.or("RENEWAL_MS", 1000);
    let git_timeout_ms = env.required("GIT_TIMEOUT_MS");
    let git_ca_bundle = env.optional("GIT_CA_BUNDLE");
    let max_pending_results = env.or("MAX_PENDING_RESULTS", 100);
    let repository_cache = repository_cache(env);
    Some(IndexerConfig {
        common: common?,
        slots: slots?,
        max_build_memory_bytes: max_build_memory_bytes?,
        renewal_ms,
        git_timeout_ms: git_timeout_ms?,
        git_ca_bundle,
        max_pending_results,
        repository_cache: repository_cache?,
    })
}

/// The cache its three variables describe together; without any of them there is no cache.
fn repository_cache(env: &mut Variables) -> Option<Option<RepositoryCacheConfig>> {
    let absent: Vec<String> = REPOSITORY_CACHE_SETTINGS
        .into_iter()
        .filter(|setting| env.text(setting).is_none())
        .map(|setting| format!("{PREFIX}{setting}"))
        .collect();
    if absent.len() == REPOSITORY_CACHE_SETTINGS.len() {
        return Some(None);
    }
    let [max_bytes, min_free_disk_bytes, max_idle_hours] = REPOSITORY_CACHE_SETTINGS;
    let max_bytes = env.optional(max_bytes);
    let min_free_disk_bytes = env.optional(min_free_disk_bytes);
    let max_idle_hours = env.optional(max_idle_hours);
    if !absent.is_empty() {
        env.invalid.push(format!(
            "the repository cache needs its three variables together, missing: {}",
            absent.join(", ")
        ));
    }
    Some(Some(RepositoryCacheConfig {
        max_bytes: max_bytes?,
        min_free_disk_bytes: min_free_disk_bytes?,
        max_idle_hours: max_idle_hours?,
    }))
}

/// The segment of a storage backend's variables: the backend name with its letters in upper case and `-` as `_`.
fn backend_segment(backend: &str) -> String {
    backend.to_ascii_uppercase().replace('-', "_")
}

/// The variable of a storage backend's setting.
pub(super) fn storage_variable(backend: &str, setting: &str) -> String {
    format!("{PREFIX}STORAGE_{}_{setting}", backend_segment(backend))
}

/// The backends `STORAGE_BACKENDS` names, each from its `STORAGE_<segment>_<setting>` variables. Backend names
/// that differ only in letter case or in `-` and `_` have the same variables, so a declaration with both is refused.
fn storage(env: &mut Variables) -> Option<Vec<StorageConfig>> {
    const DECLARATION: &str = "CORFEDO_STORAGE_BACKENDS";
    let backends = env.list("STORAGE_BACKENDS")?;
    let mut owners = BTreeMap::new();
    for backend in &backends {
        if corfedo_storage::validate_backend(backend).is_err() {
            env.invalid.push(format!(
                "{DECLARATION}: {backend:?} is not 1 to 128 ASCII letters, digits, `_` and `-`"
            ));
            return None;
        }
        let segment = backend_segment(backend);
        for setting in ["KIND"]
            .into_iter()
            .chain(LOCAL_SETTINGS)
            .chain(S3_SETTINGS)
        {
            let Some(other) = owners.insert(format!("{segment}_{setting}"), backend) else {
                continue;
            };
            env.invalid.push(if other == backend {
                format!("{DECLARATION}: {backend} is listed twice")
            } else {
                format!(
                    "{DECLARATION}: {other} and {backend} have the same variables \
                     ({PREFIX}STORAGE_{segment}_{setting})"
                )
            });
            return None;
        }
    }
    let storage: Vec<_> = backends
        .into_iter()
        .map(|backend| storage_backend(env, backend))
        .collect();
    storage.into_iter().collect()
}

fn storage_backend(env: &mut Variables, backend: String) -> Option<StorageConfig> {
    let prefix = format!("STORAGE_{}_", backend_segment(&backend));
    let name = |setting: &str| format!("{prefix}{setting}");
    let kind: Option<String> = env.required(&name("KIND"));
    match kind.as_deref() {
        Some("local") => {
            let root = env.required(&name("ROOT"));
            for setting in S3_SETTINGS {
                env.inapplicable(&name(setting), "a local backend");
            }
            Some(StorageConfig::Local {
                backend,
                root: root?,
            })
        }
        Some("s3") => {
            let bucket = env.required(&name("BUCKET"));
            let key_prefix = env.optional(&name("PREFIX")).unwrap_or_default();
            let region = env.required(&name("REGION"));
            let endpoint = env.optional(&name("ENDPOINT"));
            let force_path_style = env.or(&name("FORCE_PATH_STYLE"), false);
            let credentials_file = env.optional(&name("CREDENTIALS_FILE"));
            for setting in LOCAL_SETTINGS {
                env.inapplicable(&name(setting), "an s3 backend");
            }
            Some(StorageConfig::S3 {
                backend,
                bucket: bucket?,
                prefix: key_prefix,
                region: region?,
                endpoint,
                force_path_style,
                credentials_file,
            })
        }
        other => {
            if other.is_some() {
                env.invalid
                    .push(format!("{PREFIX}{}: must be local or s3", name("KIND")));
            }
            // Without a kind the backend's settings cannot be told apart, so none is reported as unknown.
            for setting in LOCAL_SETTINGS.into_iter().chain(S3_SETTINGS) {
                env.text(&name(setting));
            }
            None
        }
    }
}

/// The `CORFEDO_*` variables and what reading them found. Messages name variables and never hold their values.
struct Variables {
    set: BTreeMap<String, String>,
    /// Names the role reads, set or not.
    known: BTreeSet<String>,
    missing: Vec<String>,
    invalid: Vec<String>,
}

impl Variables {
    fn new(variables: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            set: variables
                .into_iter()
                .filter(|(name, _)| name.starts_with(PREFIX))
                .collect(),
            // The tracing filter is a command line argument with this variable as its source.
            known: [corfedo_telemetry::FILTER_ENV.to_owned()].into(),
            missing: Vec::new(),
            invalid: Vec::new(),
        }
    }

    /// The value of the setting's variable, unless it is not set or empty.
    fn text(&mut self, setting: &str) -> Option<String> {
        let name = format!("{PREFIX}{setting}");
        let value = self.set.get(&name).filter(|v| !v.is_empty()).cloned();
        self.known.insert(name);
        value
    }

    fn optional<T: FromStr<Err: Display>>(&mut self, setting: &str) -> Option<T> {
        match self.text(setting)?.parse() {
            Ok(value) => Some(value),
            Err(error) => {
                self.invalid.push(format!("{PREFIX}{setting}: {error}"));
                None
            }
        }
    }

    fn or<T: FromStr<Err: Display>>(&mut self, setting: &str, default: T) -> T {
        self.optional(setting).unwrap_or(default)
    }

    fn required<T: FromStr<Err: Display>>(&mut self, setting: &str) -> Option<T> {
        if self.text(setting).is_none() {
            self.missing.push(format!("{PREFIX}{setting}"));
        }
        self.optional(setting)
    }

    /// A required comma-separated list; spaces around an item are dropped.
    fn list(&mut self, setting: &str) -> Option<Vec<String>> {
        let value: String = self.required(setting)?;
        let items: Vec<String> = value
            .split(',')
            .map(|item| item.trim().to_owned())
            .collect();
        if items.iter().any(String::is_empty) {
            self.invalid
                .push(format!("{PREFIX}{setting}: empty list item"));
            return None;
        }
        Some(items)
    }

    /// A setting that the kind of its storage backend does not have.
    fn inapplicable(&mut self, setting: &str, kind: &str) {
        if self.text(setting).is_some() {
            self.invalid
                .push(format!("{PREFIX}{setting}: not a setting of {kind}"));
        }
    }

    /// `config`, or one error that names every missing, invalid and unknown variable.
    fn finish<T>(self, config: Option<T>) -> Result<T> {
        let unknown: Vec<&str> = self
            .set
            .keys()
            .filter(|name| !self.known.contains(*name))
            .map(String::as_str)
            .collect();
        let mut problems = Vec::new();
        if !self.missing.is_empty() {
            problems.push(format!(
                "missing required variables: {}",
                self.missing.join(", ")
            ));
        }
        problems.extend(self.invalid);
        if !unknown.is_empty() {
            problems.push(format!("unknown variables: {}", unknown.join(", ")));
        }
        ensure!(problems.is_empty(), "{}", problems.join("; "));
        config.context("the configuration is incomplete")
    }
}
