use corfedo_runtime::{IndexerConfig, SearchConfig, StorageConfig, config::data_dir};
use std::path::Path;

fn variables(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (format!("CORFEDO_{name}"), (*value).to_owned()))
        .collect()
}

type Pairs<'a> = Vec<(&'a str, &'a str)>;

/// `base` without the variables named in `removed`.
fn without<'a>(base: &[(&'a str, &'a str)], removed: &[&str]) -> Pairs<'a> {
    base.iter()
        .filter(|(name, _)| !removed.contains(name))
        .copied()
        .collect()
}

/// `base` with each of `changes` replacing or adding its variable.
fn with<'a>(base: &[(&'a str, &'a str)], changes: &[(&'a str, &'a str)]) -> Pairs<'a> {
    let changed: Vec<&str> = changes.iter().map(|(name, _)| *name).collect();
    let mut all = without(base, &changed);
    all.extend(changes);
    all
}

const COMMON: [(&str, &str); 8] = [
    ("PLATFORM_ENDPOINT", "https://control.example.internal:8444"),
    ("IDENTITY_CERTIFICATE", "/identity/tls.crt"),
    ("IDENTITY_KEY", "/identity/tls.key"),
    ("TRUST_BUNDLE", "/identity/ca.crt"),
    ("CONTROL_IDS", "spiffe://corfedo.test/profile/control"),
    ("DATA_DIR", "/var/lib/corfedo/node"),
    ("STORAGE_BACKENDS", "shared"),
    ("STORAGE_SHARED_KIND", "local"),
];
const ROOT: (&str, &str) = ("STORAGE_SHARED_ROOT", "/storage");

/// Every variable a search node needs.
fn search_required() -> Pairs<'static> {
    let mut all = COMMON.to_vec();
    all.extend([
        ROOT,
        ("ADVERTISED_ENDPOINT", "https://search-0.search:8443"),
        ("GATEWAY_IDS", "spiffe://corfedo.test/profile/gateway"),
        ("LOADS", "2"),
        ("TRANSFER_BYTES", "268435456"),
        ("MAX_MEMORY_BYTES", "805306368"),
        ("MAX_DISK_BYTES", "4294967296"),
        ("MAX_ASSIGNMENTS", "4096"),
        ("COMPUTE_SLOTS", "2"),
    ]);
    all
}

/// Every variable an indexer needs.
fn indexer_required() -> Pairs<'static> {
    let mut all = COMMON.to_vec();
    all.extend([
        ROOT,
        ("SLOTS", "2"),
        ("MAX_BUILD_MEMORY_BYTES", "1610612736"),
        ("GIT_TIMEOUT_MS", "300000"),
    ]);
    all
}

fn search_error(pairs: &[(&str, &str)]) -> String {
    SearchConfig::from_environment(variables(pairs))
        .err()
        .expect("the variables are refused")
        .to_string()
}

fn indexer_error(pairs: &[(&str, &str)]) -> String {
    IndexerConfig::from_environment(variables(pairs))
        .err()
        .expect("the variables are refused")
        .to_string()
}

#[test]
fn a_search_node_reads_its_required_variables_and_defaults_the_others() {
    let config = SearchConfig::from_environment(variables(&search_required())).unwrap();
    config.validate().unwrap();
    let common = &config.common;
    assert_eq!(
        common.platform_endpoint,
        "https://control.example.internal:8444"
    );
    assert_eq!(common.identity.certificate, Path::new("/identity/tls.crt"));
    assert_eq!(common.identity.key, Path::new("/identity/tls.key"));
    assert_eq!(common.trust_bundle, Path::new("/identity/ca.crt"));
    assert_eq!(
        common.control_ids,
        ["spiffe://corfedo.test/profile/control"]
    );
    assert_eq!(common.zone, None);
    assert_eq!(common.data_dir, Path::new("/var/lib/corfedo/node"));
    assert_eq!(
        (
            common.heartbeat_ms,
            common.rpc_timeout_ms,
            common.retry_ms,
            common.shutdown_ms
        ),
        (1000, 15_000, 1000, 10_000)
    );
    assert!(matches!(
        common.storage.as_slice(),
        [StorageConfig::Local { backend, root }] if backend == "shared" && root == Path::new("/storage")
    ));
    assert_eq!(config.listen, "0.0.0.0:8443".parse().unwrap());
    assert_eq!(config.advertised_endpoint, "https://search-0.search:8443");
    assert_eq!(
        config.gateway_ids,
        ["spiffe://corfedo.test/profile/gateway"]
    );
    assert_eq!(
        (config.loads, config.transfer_bytes, config.max_assignments),
        (2, 268_435_456, 4096)
    );
    assert_eq!(
        (config.max_memory_bytes, config.max_disk_bytes),
        (805_306_368, 4_294_967_296)
    );
    assert_eq!((config.compute_slots, config.compute_queue), (2, 8));
    assert_eq!(
        (config.eviction_grace_ms, config.compaction_ms),
        (1000, 1000)
    );
    assert_eq!(
        (
            config.memory_headroom_bytes,
            config.query_threads,
            config.tenant_workers
        ),
        (None, None, None)
    );
    assert_eq!(config.memory_headroom(), 805_306_368 / 3);
}

#[test]
fn a_search_node_reads_every_optional_variable() {
    let config = SearchConfig::from_environment(variables(&with(
        &search_required(),
        &[
            (
                "CONTROL_IDS",
                "spiffe://corfedo.test/profile/combined, spiffe://corfedo.test/profile/control",
            ),
            ("ZONE", "eu-central-1a"),
            ("LISTEN", "127.0.0.1:9443"),
            ("HEARTBEAT_MS", "5000"),
            ("RPC_TIMEOUT_MS", "3000"),
            ("RETRY_MS", "2000"),
            ("SHUTDOWN_MS", "30000"),
            ("MEMORY_HEADROOM_BYTES", "268435456"),
            ("COMPUTE_QUEUE", "32"),
            ("QUERY_THREADS", "4"),
            ("TENANT_WORKERS", "0"),
            ("EVICTION_GRACE_MS", "30000"),
            ("COMPACTION_MS", "15000"),
            ("LOG", "debug"),
        ],
    )))
    .unwrap();
    config.validate().unwrap();
    let common = &config.common;
    assert_eq!(
        common.control_ids,
        [
            "spiffe://corfedo.test/profile/combined",
            "spiffe://corfedo.test/profile/control"
        ]
    );
    assert_eq!(common.zone.as_deref(), Some("eu-central-1a"));
    assert_eq!(
        (
            common.heartbeat_ms,
            common.rpc_timeout_ms,
            common.retry_ms,
            common.shutdown_ms
        ),
        (5000, 3000, 2000, 30_000)
    );
    assert_eq!(config.listen, "127.0.0.1:9443".parse().unwrap());
    assert_eq!(config.memory_headroom_bytes, Some(268_435_456));
    assert_eq!(config.compute_queue, 32);
    assert_eq!(
        (config.query_threads, config.tenant_workers),
        (Some(4), Some(0))
    );
    assert_eq!(
        (config.eviction_grace_ms, config.compaction_ms),
        (30_000, 15_000)
    );
}

#[test]
fn an_indexer_reads_its_variables_and_has_no_repository_cache_without_them() {
    let config = IndexerConfig::from_environment(variables(&indexer_required())).unwrap();
    config.validate().unwrap();
    assert_eq!(
        (config.slots, config.max_build_memory_bytes),
        (2, 1_610_612_736)
    );
    assert_eq!(
        (
            config.renewal_ms,
            config.git_timeout_ms,
            config.max_pending_results
        ),
        (5000, 300_000, 100)
    );
    assert_eq!(config.git_ca_bundle, None);
    assert!(config.repository_cache.is_none());

    let config = IndexerConfig::from_environment(variables(&with(
        &indexer_required(),
        &[
            ("RENEWAL_MS", "500"),
            ("MAX_PENDING_RESULTS", "10000"),
            ("GIT_CA_BUNDLE", "/etc/corfedo/git-ca.crt"),
        ],
    )))
    .unwrap();
    assert_eq!(
        (config.renewal_ms, config.max_pending_results),
        (500, 10_000)
    );
    assert_eq!(
        config.git_ca_bundle.as_deref(),
        Some(Path::new("/etc/corfedo/git-ca.crt"))
    );
}

#[test]
fn the_repository_cache_needs_its_three_variables_together() {
    const CACHE: [(&str, &str); 3] = [
        ("REPOSITORY_CACHE_MAX_BYTES", "4294967296"),
        ("REPOSITORY_CACHE_MIN_FREE_DISK_BYTES", "2147483648"),
        ("REPOSITORY_CACHE_MAX_IDLE_HOURS", "720"),
    ];
    let config =
        IndexerConfig::from_environment(variables(&with(&indexer_required(), &CACHE))).unwrap();
    config.validate().unwrap();
    let cache = config.repository_cache.unwrap();
    assert_eq!(
        (
            cache.max_bytes,
            cache.min_free_disk_bytes,
            cache.max_idle_hours
        ),
        (4_294_967_296, 2_147_483_648, 720)
    );

    let error = indexer_error(&with(&indexer_required(), &CACHE[..1]));
    assert!(
        error.contains(
            "the repository cache needs its three variables together, missing: \
             CORFEDO_REPOSITORY_CACHE_MIN_FREE_DISK_BYTES, CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS"
        ),
        "{error}"
    );
    // A supplied variable is parsed also when another one is missing.
    let error = indexer_error(&with(
        &indexer_required(),
        &[
            ("REPOSITORY_CACHE_MAX_BYTES", "4Gi"),
            ("REPOSITORY_CACHE_MAX_IDLE_HOURS", "a month"),
        ],
    ));
    assert_eq!(
        error,
        "CORFEDO_REPOSITORY_CACHE_MAX_BYTES: invalid digit found in string; \
         CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS: invalid digit found in string; \
         the repository cache needs its three variables together, missing: \
         CORFEDO_REPOSITORY_CACHE_MIN_FREE_DISK_BYTES"
    );
    // An empty variable is not set.
    let error = indexer_error(&with(
        &indexer_required(),
        &[CACHE[0], CACHE[1], ("REPOSITORY_CACHE_MAX_IDLE_HOURS", "")],
    ));
    assert!(
        error.contains("missing: CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS"),
        "{error}"
    );
    let emptied: Vec<_> = CACHE.iter().map(|(name, _)| (*name, "")).collect();
    let config =
        IndexerConfig::from_environment(variables(&with(&indexer_required(), &emptied))).unwrap();
    assert!(config.repository_cache.is_none());
}

#[test]
fn one_message_names_every_missing_variable() {
    let error = search_error(&[]);
    for name in [
        "PLATFORM_ENDPOINT",
        "IDENTITY_CERTIFICATE",
        "IDENTITY_KEY",
        "TRUST_BUNDLE",
        "CONTROL_IDS",
        "DATA_DIR",
        "STORAGE_BACKENDS",
        "ADVERTISED_ENDPOINT",
        "GATEWAY_IDS",
        "LOADS",
        "TRANSFER_BYTES",
        "MAX_MEMORY_BYTES",
        "MAX_DISK_BYTES",
        "MAX_ASSIGNMENTS",
        "COMPUTE_SLOTS",
    ] {
        assert!(
            error.contains(&format!("CORFEDO_{name}")),
            "{name}: {error}"
        );
    }
    assert!(error.starts_with("missing required variables: "), "{error}");
    for name in [
        "HEARTBEAT_MS",
        "LISTEN",
        "COMPUTE_QUEUE",
        "ZONE",
        "QUERY_THREADS",
    ] {
        assert!(!error.contains(name), "{name}: {error}");
    }

    let error = indexer_error(&[]);
    for name in [
        "PLATFORM_ENDPOINT",
        "STORAGE_BACKENDS",
        "SLOTS",
        "MAX_BUILD_MEMORY_BYTES",
        "GIT_TIMEOUT_MS",
    ] {
        assert!(
            error.contains(&format!("CORFEDO_{name}")),
            "{name}: {error}"
        );
    }
    for name in [
        "RENEWAL_MS",
        "MAX_PENDING_RESULTS",
        "REPOSITORY_CACHE",
        "LISTEN",
    ] {
        assert!(!error.contains(name), "{name}: {error}");
    }

    // A backend's settings are required once it is declared, and an empty value is no value.
    let error = search_error(&with(
        &without(&search_required(), &["STORAGE_SHARED_ROOT", "LOADS"]),
        &[("MAX_DISK_BYTES", "")],
    ));
    assert_eq!(
        error,
        "missing required variables: CORFEDO_STORAGE_SHARED_ROOT, CORFEDO_LOADS, CORFEDO_MAX_DISK_BYTES"
    );
}

#[test]
fn an_empty_variable_counts_as_not_set() {
    let config = SearchConfig::from_environment(variables(&with(
        &search_required(),
        &[
            ("ZONE", ""),
            ("HEARTBEAT_MS", ""),
            ("COMPUTE_QUEUE", ""),
            ("QUERY_THREADS", ""),
            ("LOG", ""),
        ],
    )))
    .unwrap();
    assert_eq!(config.common.zone, None);
    assert_eq!(config.common.heartbeat_ms, 1000);
    assert_eq!(config.compute_queue, 8);
    assert_eq!(config.query_threads, None);
}

#[test]
fn unknown_variables_fail_and_are_named() {
    let error = search_error(&with(
        &search_required(),
        &[("CONFIG", "/etc/corfedo/search.json"), ("MAX_MEMORY", "1")],
    ));
    assert_eq!(
        error,
        "unknown variables: CORFEDO_CONFIG, CORFEDO_MAX_MEMORY"
    );
    // Also when its value is empty.
    let error = search_error(&with(&search_required(), &[("ZONES", "")]));
    assert_eq!(error, "unknown variables: CORFEDO_ZONES");
    // A variable of the other role is unknown.
    let error = search_error(&with(&search_required(), &[("SLOTS", "2")]));
    assert_eq!(error, "unknown variables: CORFEDO_SLOTS");
    let error = indexer_error(&with(&indexer_required(), &[("LISTEN", "0.0.0.0:8443")]));
    assert_eq!(error, "unknown variables: CORFEDO_LISTEN");
    // A backend that is not declared has no variables.
    let error = search_error(&with(
        &search_required(),
        &[("STORAGE_OTHER_KIND", "local")],
    ));
    assert_eq!(error, "unknown variables: CORFEDO_STORAGE_OTHER_KIND");

    // Variables outside the prefix are not the engine's.
    let mut other = variables(&search_required());
    other.push(("PATH".into(), "/usr/bin".into()));
    other.push(("corfedo_zone".into(), "lower case".into()));
    SearchConfig::from_environment(other).unwrap();
}

#[test]
fn a_value_that_does_not_parse_names_its_variable_without_the_value() {
    let error = search_error(&with(
        &search_required(),
        &[
            ("HEARTBEAT_MS", "not-a-number"),
            ("MAX_MEMORY_BYTES", "4Gi"),
            ("LISTEN", "search:8443"),
            ("TENANT_WORKERS", "-1"),
        ],
    ));
    for name in [
        "CORFEDO_HEARTBEAT_MS: ",
        "CORFEDO_MAX_MEMORY_BYTES: ",
        "CORFEDO_LISTEN: ",
        "CORFEDO_TENANT_WORKERS: ",
    ] {
        assert!(error.contains(name), "{name}: {error}");
    }
    for value in ["not-a-number", "4Gi", "search:8443", "-1"] {
        assert!(!error.contains(value), "{value}: {error}");
    }
    assert!(!error.contains("missing"), "{error}");

    let error = indexer_error(&with(&indexer_required(), &[("SLOTS", "4294967296")]));
    assert!(error.starts_with("CORFEDO_SLOTS: "), "{error}");
}

#[test]
fn lists_are_comma_separated_without_empty_items() {
    for list in [
        "spiffe://corfedo.test/profile/gateway,",
        ",spiffe://corfedo.test/profile/gateway",
        "spiffe://corfedo.test/profile/a, ,spiffe://corfedo.test/profile/b",
    ] {
        let error = search_error(&with(&search_required(), &[("GATEWAY_IDS", list)]));
        assert_eq!(error, "CORFEDO_GATEWAY_IDS: empty list item", "{list}");
    }
    let error = search_error(&with(
        &search_required(),
        &[("STORAGE_BACKENDS", "shared,")],
    ));
    assert!(
        error.contains("CORFEDO_STORAGE_BACKENDS: empty list item"),
        "{error}"
    );
}

const S3: [(&str, &str); 4] = [
    ("STORAGE_BACKENDS", "local,my-Store"),
    ("STORAGE_LOCAL_KIND", "local"),
    ("STORAGE_LOCAL_ROOT", "/storage"),
    ("STORAGE_MY_STORE_KIND", "s3"),
];

/// The indexer variables with a local backend `local` and an S3 backend `my-Store` of the given settings.
fn two_backends<'a>(settings: &[(&'a str, &'a str)]) -> Pairs<'a> {
    let mut all = without(
        &indexer_required(),
        &[
            "STORAGE_BACKENDS",
            "STORAGE_SHARED_KIND",
            "STORAGE_SHARED_ROOT",
        ],
    );
    all.extend(S3);
    all.extend(settings);
    all
}

#[test]
fn storage_backends_are_declared_by_name_and_read_from_their_variables() {
    let config = IndexerConfig::from_environment(variables(&two_backends(&[
        ("STORAGE_MY_STORE_BUCKET", "corfedo-artifacts"),
        ("STORAGE_MY_STORE_REGION", "eu-central-1"),
    ])))
    .unwrap();
    let [StorageConfig::Local { backend, root }, s3] = config.common.storage.as_slice() else {
        panic!("a local backend, then an S3 backend");
    };
    assert_eq!(
        (backend.as_str(), root.as_path()),
        ("local", Path::new("/storage"))
    );
    let StorageConfig::S3 {
        backend,
        bucket,
        prefix,
        region,
        endpoint,
        force_path_style,
        credentials_file,
    } = s3
    else {
        panic!("an S3 backend");
    };
    assert_eq!(
        (backend.as_str(), bucket.as_str(), region.as_str()),
        ("my-Store", "corfedo-artifacts", "eu-central-1")
    );
    assert_eq!(
        (
            prefix.as_str(),
            endpoint,
            *force_path_style,
            credentials_file
        ),
        ("", &None, false, &None)
    );

    let config = IndexerConfig::from_environment(variables(&two_backends(&[
        ("STORAGE_MY_STORE_BUCKET", "corfedo-artifacts"),
        ("STORAGE_MY_STORE_REGION", "eu-central-1"),
        ("STORAGE_MY_STORE_PREFIX", "installation"),
        ("STORAGE_MY_STORE_ENDPOINT", "https://s3.example.internal"),
        ("STORAGE_MY_STORE_FORCE_PATH_STYLE", "true"),
        (
            "STORAGE_MY_STORE_CREDENTIALS_FILE",
            "/etc/corfedo/s3-credentials.json",
        ),
    ])))
    .unwrap();
    let StorageConfig::S3 {
        prefix,
        endpoint,
        force_path_style,
        credentials_file,
        ..
    } = &config.common.storage[1]
    else {
        panic!("an S3 backend");
    };
    assert_eq!(prefix, "installation");
    assert_eq!(endpoint.as_deref(), Some("https://s3.example.internal"));
    assert!(force_path_style);
    assert_eq!(
        credentials_file.as_deref(),
        Some(Path::new("/etc/corfedo/s3-credentials.json"))
    );
}

#[test]
fn a_storage_backend_has_only_the_settings_of_its_kind() {
    let error = indexer_error(&two_backends(&[]));
    assert_eq!(
        error,
        "missing required variables: CORFEDO_STORAGE_MY_STORE_BUCKET, CORFEDO_STORAGE_MY_STORE_REGION"
    );
    let error = indexer_error(&two_backends(&[
        ("STORAGE_MY_STORE_BUCKET", "corfedo-artifacts"),
        ("STORAGE_MY_STORE_REGION", "eu-central-1"),
        ("STORAGE_MY_STORE_ROOT", "/storage"),
        ("STORAGE_LOCAL_BUCKET", "corfedo-artifacts"),
        ("STORAGE_LOCAL_FORCE_PATH_STYLE", ""),
        ("STORAGE_MY_STORE_FORCE_PATH_STYLE", "yes"),
    ]));
    assert_eq!(
        error,
        "CORFEDO_STORAGE_LOCAL_BUCKET: not a setting of a local backend; \
         CORFEDO_STORAGE_MY_STORE_FORCE_PATH_STYLE: provided string was not `true` or `false`; \
         CORFEDO_STORAGE_MY_STORE_ROOT: not a setting of an s3 backend"
    );
    let error = indexer_error(&with(
        &indexer_required(),
        &[("STORAGE_SHARED_KIND", "nfs")],
    ));
    assert_eq!(error, "CORFEDO_STORAGE_SHARED_KIND: must be local or s3");
    let error = indexer_error(&without(&indexer_required(), &["STORAGE_SHARED_KIND"]));
    assert_eq!(
        error,
        "missing required variables: CORFEDO_STORAGE_SHARED_KIND"
    );
}

#[test]
fn backend_names_with_the_same_variables_are_refused() {
    for (names, message) in [
        (
            "my-store,my_store",
            "my-store and my_store have the same variables (CORFEDO_STORAGE_MY_STORE_KIND)",
        ),
        (
            "shared,Shared",
            "shared and Shared have the same variables (CORFEDO_STORAGE_SHARED_KIND)",
        ),
        ("shared,shared", "shared is listed twice"),
        (
            "shared,a.b",
            "\"a.b\" is not 1 to 128 ASCII letters, digits, `_` and `-`",
        ),
    ] {
        let error = indexer_error(&with(
            &indexer_required(),
            &[
                ("STORAGE_BACKENDS", names),
                ("STORAGE_MY_STORE_KIND", "local"),
                ("STORAGE_MY_STORE_ROOT", "/storage"),
            ],
        ));
        assert!(
            error.contains(&format!("CORFEDO_STORAGE_BACKENDS: {message}")),
            "{names}: {error}"
        );
    }
    // Names whose variables differ are separate backends, also when one name starts with the other.
    let config = IndexerConfig::from_environment(variables(&with(
        &indexer_required(),
        &[
            ("STORAGE_BACKENDS", "shared,shared-force"),
            ("STORAGE_SHARED_FORCE_KIND", "local"),
            ("STORAGE_SHARED_FORCE_ROOT", "/other"),
        ],
    )))
    .unwrap();
    assert_eq!(config.common.storage.len(), 2);
}

#[test]
fn ready_reads_the_runtime_directory() {
    assert_eq!(
        data_dir(variables(&[
            ("DATA_DIR", "/var/lib/corfedo/node"),
            ("SLOTS", "2")
        ]))
        .unwrap(),
        Path::new("/var/lib/corfedo/node")
    );
    for unset in [variables(&[]), variables(&[("DATA_DIR", "")])] {
        assert_eq!(
            data_dir(unset).unwrap_err().to_string(),
            "missing required variable: CORFEDO_DATA_DIR"
        );
    }
}

/// The whole error of validating the search configuration that `changes` to the required variables give.
fn search_invalid(changes: &[(&str, &str)]) -> String {
    let config =
        SearchConfig::from_environment(variables(&with(&search_required(), changes))).unwrap();
    format!("{:#}", config.validate().unwrap_err())
}

/// The whole error of validating the indexer configuration that `changes` to the required variables give.
fn indexer_invalid(changes: &[(&str, &str)]) -> String {
    let config =
        IndexerConfig::from_environment(variables(&with(&indexer_required(), changes))).unwrap();
    format!("{:#}", config.validate().unwrap_err())
}

#[test]
fn a_value_that_fails_validation_names_its_variable() {
    const S3: [(&str, &str); 4] = [
        ("STORAGE_SHARED_ROOT", ""),
        ("STORAGE_SHARED_KIND", "s3"),
        ("STORAGE_SHARED_BUCKET", "corfedo-artifacts"),
        ("STORAGE_SHARED_REGION", "eu-central-1"),
    ];
    let s3 = |name: &'static str, value: &'static str| {
        let mut changes = S3.to_vec();
        changes.retain(|(changed, _)| *changed != name);
        changes.push((name, value));
        search_invalid(&changes)
    };
    // An executable without S3 storage refuses the backend's kind before it checks the backend's settings.
    let s3_setting = |expected: &'static str| {
        if cfg!(feature = "s3") {
            expected
        } else {
            "CORFEDO_STORAGE_SHARED_KIND: this executable is built without S3 storage"
        }
    };
    for (error, expected) in [
        (
            search_invalid(&[("PLATFORM_ENDPOINT", "http://control.example.internal:8444")]),
            "CORFEDO_PLATFORM_ENDPOINT: plaintext endpoints must be loopback",
        ),
        (
            search_invalid(&[("PLATFORM_ENDPOINT", "http://127.0.0.1:8444")]),
            "CORFEDO_PLATFORM_ENDPOINT: endpoint must use https",
        ),
        (
            search_invalid(&[("PLATFORM_ENDPOINT", "control:8444")]),
            "CORFEDO_PLATFORM_ENDPOINT: ",
        ),
        (
            search_invalid(&[("ADVERTISED_ENDPOINT", "http://localhost:8443")]),
            "CORFEDO_ADVERTISED_ENDPOINT: endpoint must use https",
        ),
        (
            search_invalid(&[("ADVERTISED_ENDPOINT", "search-0.search")]),
            "CORFEDO_ADVERTISED_ENDPOINT: ",
        ),
        (
            search_invalid(&[(
                "CONTROL_IDS",
                "spiffe://corfedo.test/profile/control,https://corfedo.test/profile/control",
            )]),
            "CORFEDO_CONTROL_IDS: https://corfedo.test/profile/control",
        ),
        (
            search_invalid(&[("GATEWAY_IDS", "spiffe://corfedo.test/a/../b")]),
            "CORFEDO_GATEWAY_IDS: spiffe://corfedo.test/a/../b",
        ),
        (
            s3("STORAGE_SHARED_ENDPOINT", "http://s3.example.internal:9000"),
            s3_setting("CORFEDO_STORAGE_SHARED_ENDPOINT: plaintext endpoints must be loopback"),
        ),
        (
            s3("STORAGE_SHARED_ENDPOINT", "s3.example.internal"),
            s3_setting("CORFEDO_STORAGE_SHARED_ENDPOINT: "),
        ),
        (
            s3("STORAGE_SHARED_BUCKET", "Corfedo"),
            s3_setting("CORFEDO_STORAGE_SHARED_BUCKET: "),
        ),
        (
            s3("STORAGE_SHARED_PREFIX", "/installation"),
            s3_setting("CORFEDO_STORAGE_SHARED_PREFIX: "),
        ),
        (
            s3("STORAGE_SHARED_CREDENTIALS_FILE", "s3-credentials.json"),
            s3_setting("CORFEDO_STORAGE_SHARED_CREDENTIALS_FILE: "),
        ),
        (
            search_invalid(&[("STORAGE_SHARED_ROOT", "storage")]),
            "CORFEDO_STORAGE_SHARED_ROOT: ",
        ),
        (
            search_invalid(&[("IDENTITY_KEY", "tls.key")]),
            "CORFEDO_IDENTITY_KEY: ",
        ),
        (
            search_invalid(&[("TRUST_BUNDLE", "ca.crt")]),
            "CORFEDO_TRUST_BUNDLE: ",
        ),
        (
            search_invalid(&[("DATA_DIR", "node")]),
            "CORFEDO_DATA_DIR: ",
        ),
        (
            search_invalid(&[("ZONE", &"z".repeat(65))]),
            "CORFEDO_ZONE: ",
        ),
        (
            search_invalid(&[("HEARTBEAT_MS", "5")]),
            "CORFEDO_HEARTBEAT_MS: interval must be 10..60000 ms",
        ),
        (
            search_invalid(&[("RPC_TIMEOUT_MS", "70000")]),
            "CORFEDO_RPC_TIMEOUT_MS: ",
        ),
        (search_invalid(&[("RETRY_MS", "0")]), "CORFEDO_RETRY_MS: "),
        (
            search_invalid(&[("SHUTDOWN_MS", "50")]),
            "CORFEDO_SHUTDOWN_MS: ",
        ),
        (search_invalid(&[("LOADS", "0")]), "CORFEDO_LOADS: "),
        (
            search_invalid(&[("COMPUTE_SLOTS", "257")]),
            "CORFEDO_COMPUTE_SLOTS: ",
        ),
        (
            search_invalid(&[("COMPUTE_QUEUE", "4097")]),
            "CORFEDO_COMPUTE_QUEUE: ",
        ),
        (
            search_invalid(&[("QUERY_THREADS", "0")]),
            "CORFEDO_QUERY_THREADS: ",
        ),
        (
            search_invalid(&[("TENANT_WORKERS", "257")]),
            "CORFEDO_TENANT_WORKERS: ",
        ),
        (
            search_invalid(&[("MAX_ASSIGNMENTS", "16385")]),
            "CORFEDO_MAX_ASSIGNMENTS: ",
        ),
        (
            search_invalid(&[("TRANSFER_BYTES", "0")]),
            "CORFEDO_TRANSFER_BYTES: ",
        ),
        (
            search_invalid(&[("MAX_MEMORY_BYTES", "1024")]),
            "CORFEDO_MAX_MEMORY_BYTES: ",
        ),
        (
            search_invalid(&[("MEMORY_HEADROOM_BYTES", "805306368")]),
            "CORFEDO_MEMORY_HEADROOM_BYTES: ",
        ),
        (
            search_invalid(&[("MAX_DISK_BYTES", "1024")]),
            "CORFEDO_MAX_DISK_BYTES: ",
        ),
        (
            search_invalid(&[("EVICTION_GRACE_MS", "300001")]),
            "CORFEDO_EVICTION_GRACE_MS: ",
        ),
        (
            search_invalid(&[("COMPACTION_MS", "1")]),
            "CORFEDO_COMPACTION_MS: ",
        ),
        (indexer_invalid(&[("SLOTS", "65")]), "CORFEDO_SLOTS: "),
        (
            indexer_invalid(&[("MAX_BUILD_MEMORY_BYTES", "1024")]),
            "CORFEDO_MAX_BUILD_MEMORY_BYTES: ",
        ),
        (
            indexer_invalid(&[("RENEWAL_MS", "1")]),
            "CORFEDO_RENEWAL_MS: ",
        ),
        (
            indexer_invalid(&[("GIT_TIMEOUT_MS", "1")]),
            "CORFEDO_GIT_TIMEOUT_MS: ",
        ),
        (
            indexer_invalid(&[("GIT_CA_BUNDLE", "/missing/git-ca.crt")]),
            "CORFEDO_GIT_CA_BUNDLE: ",
        ),
        (
            indexer_invalid(&[("MAX_PENDING_RESULTS", "1")]),
            "CORFEDO_MAX_PENDING_RESULTS: ",
        ),
        (
            indexer_invalid(&[
                ("REPOSITORY_CACHE_MAX_BYTES", "1024"),
                ("REPOSITORY_CACHE_MIN_FREE_DISK_BYTES", "0"),
                ("REPOSITORY_CACHE_MAX_IDLE_HOURS", "720"),
            ]),
            "CORFEDO_REPOSITORY_CACHE_MAX_BYTES: ",
        ),
        (
            indexer_invalid(&[
                ("REPOSITORY_CACHE_MAX_BYTES", "4294967296"),
                ("REPOSITORY_CACHE_MIN_FREE_DISK_BYTES", "0"),
                ("REPOSITORY_CACHE_MAX_IDLE_HOURS", "0"),
            ]),
            "CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS: ",
        ),
    ] {
        assert!(error.starts_with(expected), "{expected} in {error}");
    }

    let config = SearchConfig::from_environment(variables(&search_required())).unwrap();
    let error = config.validate_trust_domain("other.test").unwrap_err();
    assert!(
        error.to_string().starts_with("CORFEDO_CONTROL_IDS: "),
        "{error}"
    );
    let config = SearchConfig::from_environment(variables(&with(
        &search_required(),
        &[("CONTROL_IDS", "spiffe://other.test/profile/control")],
    )))
    .unwrap();
    let error = config.validate_trust_domain("other.test").unwrap_err();
    assert!(
        error.to_string().starts_with("CORFEDO_GATEWAY_IDS: "),
        "{error}"
    );
}
