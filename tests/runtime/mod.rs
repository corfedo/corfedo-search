#![allow(dead_code)]
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::{CommonConfig, IndexerConfig, SearchConfig, StorageConfig};
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};
#[path = "tls.rs"]
pub mod tls;
/// TLS material shared by every server and client in this test process.
pub fn tls() -> &'static tls::Material {
    static MATERIAL: std::sync::OnceLock<tls::Material> = std::sync::OnceLock::new();
    MATERIAL.get_or_init(|| {
        let root = option_env!("CARGO_TARGET_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = root.join(format!("corfedo-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let material = tls::Material::generate(&dir);
        // Test servers build TLS configurations outside the engine's serve path.
        let _ = rustls::crypto::ring::default_provider().install_default();
        material
    })
}

pub const TENANT: &str = "11111111-1111-4111-8111-111111111111";
pub const BUILD: &str = "22222222-2222-4222-8222-222222222222";
/// Settings of the search node `corfedo-test`; [`indexer_config`] swaps in the indexer identity.
pub fn common(root: &Path) -> CommonConfig {
    CommonConfig {
        platform_endpoint: "https://127.0.0.1:1".into(),
        identity: tls().search.config(),
        trust_bundle: tls().ca.clone(),
        control_ids: vec![tls::CONTROL_ID.into()],
        zone: None,
        data_dir: root.join("runtime"),
        heartbeat_ms: 20,
        rpc_timeout_ms: 1000,
        retry_ms: 20,
        shutdown_ms: 100,
        storage: vec![StorageConfig::Local {
            backend: "local".into(),
            root: root.join("objects"),
        }],
    }
}

pub fn node_config(root: &Path) -> SearchConfig {
    SearchConfig {
        common: common(root),
        listen: "127.0.0.1:0".parse().unwrap(),
        advertised_endpoint: "https://127.0.0.1:1".into(),
        gateway_ids: vec![tls::GATEWAY_ID.into()],
        loads: 2,
        transfer_bytes: 8 * 1024 * 1024,
        max_memory_bytes: 256 * 1024 * 1024,
        memory_headroom_bytes: None,
        max_disk_bytes: 64 * 1024 * 1024,
        max_assignments: 100,
        compute_slots: 2,
        compute_queue: 2,
        query_threads: None,
        tenant_workers: None,
        eviction_grace_ms: 100,
        compaction_ms: 20,
    }
}

pub fn indexer_config(root: &Path) -> IndexerConfig {
    IndexerConfig {
        common: CommonConfig {
            identity: tls().indexer.config(),
            ..common(root)
        },
        slots: 2,
        max_build_memory_bytes: 256 * 1024 * 1024,
        renewal_ms: 20,
        git_timeout_ms: 10000,
        git_ca_bundle: None,
        max_pending_results: 16,
        repository_cache: None,
    }
}

fn variable(name: &str, value: impl ToString) -> (String, String) {
    (format!("CORFEDO_{name}"), value.to_string())
}

fn path_variable(name: &str, path: &Path) -> (String, String) {
    variable(name, path.display())
}

fn common_variables(common: &CommonConfig) -> Vec<(String, String)> {
    let mut variables = vec![
        variable("PLATFORM_ENDPOINT", &common.platform_endpoint),
        path_variable("IDENTITY_CERTIFICATE", &common.identity.certificate),
        path_variable("IDENTITY_KEY", &common.identity.key),
        path_variable("TRUST_BUNDLE", &common.trust_bundle),
        variable("CONTROL_IDS", common.control_ids.join(",")),
        path_variable("DATA_DIR", &common.data_dir),
        variable("HEARTBEAT_MS", common.heartbeat_ms),
        variable("RPC_TIMEOUT_MS", common.rpc_timeout_ms),
        variable("RETRY_MS", common.retry_ms),
        variable("SHUTDOWN_MS", common.shutdown_ms),
    ];
    variables.extend(common.zone.iter().map(|zone| variable("ZONE", zone)));
    let mut backends = Vec::new();
    for storage in &common.storage {
        let StorageConfig::Local { backend, root } = storage else {
            panic!("the test processes store on disk");
        };
        let segment = backend.to_ascii_uppercase().replace('-', "_");
        variables.push(variable(&format!("STORAGE_{segment}_KIND"), "local"));
        variables.push(path_variable(&format!("STORAGE_{segment}_ROOT"), root));
        backends.push(backend.as_str());
    }
    variables.push(variable("STORAGE_BACKENDS", backends.join(",")));
    variables
}

/// The environment variables that configure a search process as `config`.
pub fn search_variables(config: &SearchConfig) -> Vec<(String, String)> {
    let mut variables = common_variables(&config.common);
    variables.extend([
        variable("LISTEN", config.listen),
        variable("ADVERTISED_ENDPOINT", &config.advertised_endpoint),
        variable("GATEWAY_IDS", config.gateway_ids.join(",")),
        variable("LOADS", config.loads),
        variable("TRANSFER_BYTES", config.transfer_bytes),
        variable("MAX_MEMORY_BYTES", config.max_memory_bytes),
        variable("MAX_DISK_BYTES", config.max_disk_bytes),
        variable("MAX_ASSIGNMENTS", config.max_assignments),
        variable("COMPUTE_SLOTS", config.compute_slots),
        variable("COMPUTE_QUEUE", config.compute_queue),
        variable("EVICTION_GRACE_MS", config.eviction_grace_ms),
        variable("COMPACTION_MS", config.compaction_ms),
    ]);
    let optional = [
        (
            "MEMORY_HEADROOM_BYTES",
            config.memory_headroom_bytes.map(|n| n.to_string()),
        ),
        ("QUERY_THREADS", config.query_threads.map(|n| n.to_string())),
        (
            "TENANT_WORKERS",
            config.tenant_workers.map(|n| n.to_string()),
        ),
    ];
    for (name, value) in optional {
        variables.extend(value.map(|value| variable(name, value)));
    }
    variables
}

/// The environment variables that configure an indexer process as `config`.
pub fn indexer_variables(config: &IndexerConfig) -> Vec<(String, String)> {
    let mut variables = common_variables(&config.common);
    variables.extend([
        variable("SLOTS", config.slots),
        variable("MAX_BUILD_MEMORY_BYTES", config.max_build_memory_bytes),
        variable("RENEWAL_MS", config.renewal_ms),
        variable("GIT_TIMEOUT_MS", config.git_timeout_ms),
        variable("MAX_PENDING_RESULTS", config.max_pending_results),
    ]);
    if let Some(bundle) = &config.git_ca_bundle {
        variables.push(path_variable("GIT_CA_BUNDLE", bundle));
    }
    if let Some(cache) = &config.repository_cache {
        variables.extend([
            variable("REPOSITORY_CACHE_MAX_BYTES", cache.max_bytes),
            variable(
                "REPOSITORY_CACHE_MIN_FREE_DISK_BYTES",
                cache.min_free_disk_bytes,
            ),
            variable("REPOSITORY_CACHE_MAX_IDLE_HOURS", cache.max_idle_hours),
        ]);
    }
    variables
}

/// The engine executable `program` in `mode`, configured by `variables` alone: `CORFEDO_*` variables of the test
/// process are not passed on.
pub fn engine(
    program: &str,
    mode: &str,
    variables: impl IntoIterator<Item = (String, String)>,
) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.arg(mode);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("CORFEDO_") {
            command.env_remove(name);
        }
    }
    command.envs(variables);
    command
}

/// Sends the signal `name` (`TERM`, `INT`) to a running engine process.
pub fn signal(child: &tokio::process::Child, name: &str) {
    let pid = child.id().expect("a running process").to_string();
    let sent = std::process::Command::new("kill")
        .args([&format!("-{name}"), &pid])
        .status()
        .unwrap();
    assert!(sent.success());
}

pub fn content(build: u128, revision: &str) -> ContentIdentity {
    ContentIdentity {
        tenant_id: TENANT.parse().unwrap(),
        repository_id: RepositoryId::new(42).unwrap(),
        build: BuildAttemptIdentity {
            build_id: uuid::Uuid::from_u128(build).to_string().parse().unwrap(),
            attempt: BuildAttemptNumber::new(1).unwrap(),
        },
        revision: SourceRevision::new(revision.into()).unwrap(),
    }
}

pub fn build(
    root: &Path,
    id: u128,
    files: &[(&str, &str)],
    partition: usize,
) -> corfedo_indexer::BuildOutput {
    build_repository(root, id, 42, files, partition)
}

/// [`build`] of the given repository.
pub fn build_repository(
    root: &Path,
    id: u128,
    repository: u64,
    files: &[(&str, &str)],
    partition: usize,
) -> corfedo_indexer::BuildOutput {
    let mut content = content(id, &"a".repeat(40));
    content.repository_id = RepositoryId::new(repository).unwrap();
    let source = root.join(format!("source-{id}"));
    std::fs::create_dir_all(&source).unwrap();
    for (p, v) in files {
        let path = source.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, v).unwrap();
    }
    corfedo_indexer::build(
        &source,
        &corfedo_indexer::BuildOptions {
            content,
            committed_at: FIXTURE_COMMITTED_AT,
            output: root.join(format!("output-{id}")),
            backend: "local".into(),
            key_prefix: StorageKey::new(format!("builds/{id}")).unwrap(),
            exclusions: corfedo_indexer::ExclusionPolicy {
                max_file_bytes: partition as u64,
                ..Default::default()
            },
            partition_bytes: partition,
            repository_name: format!("acme/repository-{repository}"),
            evidence_budget: Default::default(),
            dependencies: true,
            credentials: corfedo_indexer::credentials::CredentialPolicy {
                mask: true,
                fingerprint_key: corfedo_indexer::credentials::FingerprintKey::new([7; 32]),
            },
        },
        &Default::default(),
        |_| {},
    )
    .unwrap()
}

/// Sets the node's memory headroom so that loads may use `managed` bytes.
pub fn managing(config: &mut SearchConfig, managed: u64) {
    config.memory_headroom_bytes = Some(config.max_memory_bytes - config.overlap_pool() - managed);
    assert_eq!(config.managed_memory_bytes(), managed);
}

/// The memory a node charges for loading the build's shard: what it declares and the load's
/// transient memory.
pub fn shard_peak(output: &corfedo_indexer::BuildOutput) -> u64 {
    let shard = output
        .artifacts
        .iter()
        .find(|(a, _)| a.kind() == ArtifactKind::Shard)
        .expect("shard")
        .0
        .resident_bytes();
    shard + corfedo_shard::SHARD_LOAD_BYTES
}

/// The module share the build's partition 0 declares beside its reader and superindex share.
pub fn module_share(output: &corfedo_indexer::BuildOutput) -> u64 {
    let (_, path) = output
        .artifacts
        .iter()
        .find(|(a, _)| {
            a.kind() == ArtifactKind::Shard && a.partition().is_some_and(|p| p.ordinal() == 0)
        })
        .expect("partition 0");
    let bytes = std::fs::read(path).unwrap();
    let (_, sections) = corfedo_shard::decode_sections(&bytes).unwrap();
    let section =
        &bytes[sections[corfedo_shard::layout::SECTION_MODULE_INDEX as usize - 1].clone()];
    corfedo_shard::ModuleLayout::parse(section)
        .unwrap()
        .share_bytes()
}

/// Waits until the tenant's module index in service holds exactly `builds`, and returns it.
pub async fn indexed(
    node: &corfedo_host::search::Node,
    builds: &[BuildPin],
) -> corfedo_discovery::index::DiscoverySnapshot {
    let mut changed = node.subscribe();
    loop {
        if let Some(index) = node.module_index(TENANT.parse().unwrap())
            && index.builds() == builds
        {
            return index;
        }
        tokio::time::timeout(Duration::from_secs(30), changed.changed())
            .await
            .expect("module index watchdog")
            .unwrap();
    }
}

/// The module index section of `repository` named `name`, with a valid module per path.
pub fn module_section(repository: u64, name: &str, paths: &[&str]) -> Vec<u8> {
    let modules: Vec<_> = paths.iter().map(|path| module(repository, path)).collect();
    corfedo_module_extract::encode_module_index(name, &modules).unwrap()
}

/// Publishes the one-partition shard of `build` of the test tenant's `repository` with the
/// module index section `section`. Beside its reader and superindex share it declares the
/// section's module share, or `kept` bytes when given.
pub async fn module_shard(
    root: &Path,
    local: &corfedo_storage::LocalFs,
    repository: u64,
    build: u128,
    section: &[u8],
    kept: Option<u64>,
) -> ArtifactReference {
    let partition = Partition::new(0, 1).unwrap();
    partition_shard(root, local, repository, build, partition, section, kept).await
}

/// Publishes `partition` of `build` of the test tenant's `repository`, a partition 0 with the
/// module index section `section`. Beside its reader and superindex share it declares the
/// section's module share, or `kept` bytes when given.
pub async fn partition_shard(
    root: &Path,
    local: &corfedo_storage::LocalFs,
    repository: u64,
    build: u128,
    partition: Partition,
    section: &[u8],
    kept: Option<u64>,
) -> ArtifactReference {
    edited_shard(
        root,
        local,
        repository,
        build,
        partition,
        section,
        kept,
        |_| {},
    )
    .await
}

/// Publishes a shard as [`partition_shard`] does, with its encoded bytes changed by `edit`
/// before they are hashed.
#[allow(clippy::too_many_arguments)]
pub async fn edited_shard(
    root: &Path,
    local: &corfedo_storage::LocalFs,
    repository: u64,
    build: u128,
    partition: Partition,
    section: &[u8],
    kept: Option<u64>,
    edit: impl FnOnce(&mut Vec<u8>),
) -> ArtifactReference {
    use corfedo_shard::{ArtifactHeader, FORMAT_VERSION, FileInput, encode_shard};
    let mut content = content(build, &"a".repeat(40));
    content.repository_id = RepositoryId::new(repository).unwrap();
    let id: ArtifactId = uuid::Uuid::new_v4().to_string().parse().unwrap();
    let header = ArtifactHeader {
        content,
        artifact_id: id,
        kind: ArtifactKind::Shard,
        partition: Some(partition),
    };
    let bytes = encode_shard(
        &header,
        vec![FileInput {
            path: RepositoryPath::new(format!("{}.txt", partition.ordinal())).unwrap(),
            language: "text".into(),
            content: format!("repository {repository} build {build}").into_bytes(),
            symbols: vec![],
            class: Default::default(),
        }],
        section.to_vec(),
    )
    .unwrap();
    let mut bytes = bytes;
    edit(&mut bytes);
    let kept = kept.unwrap_or_else(|| {
        corfedo_shard::ModuleLayout::parse(section).map_or(0, |l| l.share_bytes())
    });
    let reference = ArtifactReference::new(
        id,
        header.content,
        ArtifactKind::Shard,
        ArtifactFormatVersion::new(FORMAT_VERSION).unwrap(),
        header.partition,
        <sha2::Sha256 as sha2::Digest>::digest(&bytes).into(),
        bytes.len() as u64,
        StorageLocation::new(
            "local".into(),
            StorageKey::new(format!("modules/{id}")).unwrap(),
        )
        .unwrap(),
        corfedo_shard::shard_resident_bytes(&bytes).unwrap() + kept,
    )
    .unwrap();
    let path = root.join(format!("{id}.shard"));
    std::fs::write(&path, bytes).unwrap();
    corfedo_storage::ArtifactStorage::publish(local, &path, &reference)
        .await
        .unwrap();
    reference
}

/// An assignment snapshot at `revision` of the shards with their assignment revisions.
pub fn placed(
    node: &NodeIdentity,
    revision: u64,
    shards: &[(&ArtifactReference, u64)],
) -> p::AssignmentSnapshot {
    p::AssignmentSnapshot {
        node: Some(node.into()),
        snapshot_revision: revision,
        search: shards
            .iter()
            .map(|(a, assignment_revision)| p::SearchPlacement {
                artifact: Some((*a).into()),
                assignment_revision: *assignment_revision,
            })
            .collect(),
    }
}

/// The readiness of the placement of `a`.
pub fn placement_state(
    node: &corfedo_host::search::Node,
    a: &ArtifactReference,
) -> (p::PlacementState, Option<String>) {
    let report = node.readiness();
    let r = report
        .artifacts
        .iter()
        .find(|r| r.artifact_id == a.id().as_uuid().as_bytes())
        .expect("placement");
    (r.state(), r.diagnostics.first().map(|d| d.message.clone()))
}

/// Waits until `done` holds for the node's readiness.
pub async fn until(node: &corfedo_host::search::Node, mut done: impl FnMut() -> bool) {
    let mut changed = node.subscribe();
    while !done() {
        tokio::time::timeout(Duration::from_secs(30), changed.changed())
            .await
            .unwrap_or_else(|_| panic!("no change within 30 s: {:?}", node.readiness()))
            .unwrap();
    }
}

/// The build of `output`.
pub fn build_pin(output: &corfedo_indexer::BuildOutput) -> BuildPin {
    BuildPin::from(output.artifacts[0].0.content())
}

/// Text of `len` bytes with few repeated grams, so a shard of it declares much memory.
pub fn varied_text(len: usize) -> String {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[(state % 36) as usize])
        })
        .collect()
}

/// `reference` declaring `resident` bytes.
pub fn declaring(reference: &ArtifactReference, resident: u64) -> ArtifactReference {
    ArtifactReference::new(
        reference.id(),
        reference.content().clone(),
        reference.kind(),
        reference.format(),
        reference.partition(),
        *reference.sha256(),
        reference.size_bytes(),
        reference.location().clone(),
        resident,
    )
    .unwrap()
}

pub async fn upload(
    store: &dyn corfedo_storage::ArtifactStorage,
    output: &corfedo_indexer::BuildOutput,
) {
    for (a, path) in &output.artifacts {
        store.publish(path, a).await.unwrap();
    }
    store
        .publish(&output.manifest_path, &output.manifest_reference)
        .await
        .unwrap();
}

pub fn snapshot(
    node: &NodeIdentity,
    revision: u64,
    output: Option<&corfedo_indexer::BuildOutput>,
) -> p::AssignmentSnapshot {
    let mut snapshot = p::AssignmentSnapshot {
        node: Some(node.into()),
        snapshot_revision: revision,
        ..Default::default()
    };
    if let Some(output) = output {
        snapshot.search = output
            .artifacts
            .iter()
            .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
            .map(|(a, _)| p::SearchPlacement {
                artifact: Some(a.into()),
                assignment_revision: revision,
            })
            .collect();
    }
    snapshot
}

/// A shard reference of the test tenant's `repository` whose object does not exist, with a
/// storage key of the platform's shape.
pub fn synthetic_reference(
    repository: u64,
    build: u128,
    partition: Partition,
) -> ArtifactReference {
    let mut content = content(build, &"a".repeat(40));
    content.repository_id = RepositoryId::new(repository).unwrap();
    let id = uuid::Uuid::new_v4();
    let key = format!(
        "attempts/{TENANT}/{repository}/{}/1/{}/{id}.corfedo",
        uuid::Uuid::from_u128(build),
        uuid::Uuid::new_v4().simple()
    );
    ArtifactReference::new(
        id.to_string().parse().unwrap(),
        content,
        ArtifactKind::Shard,
        ArtifactFormatVersion::new(corfedo_shard::FORMAT_VERSION).unwrap(),
        Some(partition),
        [7; 32],
        1024,
        StorageLocation::new("local".into(), StorageKey::new(key).unwrap()).unwrap(),
        1024,
    )
    .unwrap()
}

/// Reconciles `snapshot` as the node's control task does.
pub async fn assign(
    node: &Arc<corfedo_host::search::Node>,
    snapshot: p::AssignmentSnapshot,
) -> anyhow::Result<()> {
    node.reconcile(snapshot).await
}

/// A valid module of `repository` at `path`.
pub fn module(repository: u64, path: &str) -> corfedo_module_extract::ModuleMetadata {
    corfedo_module_extract::ModuleMetadata {
        identity: corfedo_module_extract::ModuleIdentity {
            repository_id: RepositoryId::new(repository).unwrap(),
            path: path.into(),
        },
        filenames: vec!["a.rs".into()],
        identifiers: vec![("alpha".into(), 1)],
        imports: vec![],
        import_terms: vec![],
        concepts: vec![],
        file_count: 1,
        source_file_count: 1,
        total_lines: 1,
        symbol_count: 1,
        has_entrypoint: false,
        quality_millis: 500,
        category: "source".into(),
        diagnostics: vec![],
    }
}

/// The state and first diagnostic code of each search entry in `report`.
pub fn entry_states(
    report: &p::ReportReadinessRequest,
) -> Vec<(p::PlacementState, Option<String>)> {
    let state = |state: p::PlacementState, diagnostics: &[p::Diagnostic]| {
        (state, diagnostics.first().map(|d| d.code.clone()))
    };
    report
        .artifacts
        .iter()
        .map(|a| state(a.state(), &a.diagnostics))
        .collect()
}

/// The readiness of an entry the node refused alone with `code`.
pub fn refused_entry(code: &str) -> (p::PlacementState, Option<String>) {
    (p::PlacementState::Failed, Some(code.into()))
}

pub async fn ready(node: &corfedo_host::search::Node) {
    let mut changed = node.subscribe();
    loop {
        let report = node.readiness();
        if !report.artifacts.is_empty()
            && report
                .artifacts
                .iter()
                .all(|a| a.state == p::PlacementState::Ready as i32)
        {
            return;
        }
        tokio::time::timeout(Duration::from_secs(30), changed.changed())
            .await
            .expect("readiness watchdog")
            .unwrap();
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Register(p::RegisterNodeRequest),
    Heartbeat(p::HeartbeatRequest),
    Claim(u32),
    Renew(p::AttemptAuthority),
    Progress(p::ReportBuildProgressRequest),
    Complete(p::CompleteBuildRequest),
    Ready(p::ReportReadinessRequest),
    /// A readiness report the platform failed with `readiness_failure`.
    ReadyFailed(p::ReportReadinessRequest),
    /// A node announcing its stop.
    Stop(p::StopNodeRequest),
    Watch,
    /// A purge feed call with the indexer's position.
    Purges(Option<u64>),
}
type WatchConnection = (
    p::NodeIdentity,
    mpsc::Sender<Result<p::AssignmentPart, Status>>,
);
type IssuedBuilds = BTreeMap<Vec<u8>, u32>;
#[derive(Clone)]
pub struct FakePlatform {
    pub assignments: Arc<Mutex<VecDeque<p::BuildAssignment>>>,
    pub issued: Arc<Mutex<IssuedBuilds>>,
    pub registration_override: Arc<Mutex<Option<p::RegisterNodeResponse>>>,
    /// While set, a registration is answered only after a permit of `registration_gate`.
    pub block_registration: Arc<AtomicBool>,
    pub registration_gate: Arc<Semaphore>,
    /// While set, registration, heartbeat and claim calls fail with this status.
    pub control_failure: Arc<Mutex<Option<Status>>>,
    pub block_completion: Arc<AtomicBool>,
    pub completion_override: Arc<Mutex<Option<p::CompleteBuildResponse>>>,
    pub receipt_mode: Arc<AtomicBool>,
    pub completion_gate: Arc<Semaphore>,
    pub block_progress: Arc<AtomicBool>,
    pub progress_gate: Arc<Semaphore>,
    pub events: mpsc::UnboundedSender<Event>,
    pub renew_decision: Arc<AtomicI32>,
    pub renew_delay_ms: Arc<std::sync::atomic::AtomicU64>,
    /// While set, a renewal is answered only after a permit of `renewal_gate`.
    pub block_renewal: Arc<AtomicBool>,
    pub renewal_gate: Arc<Semaphore>,
    pub renew_expiry: Arc<Mutex<Option<prost_types::Timestamp>>>,
    pub lifecycle_decision: Arc<AtomicI32>,
    /// The decision that answers a stop announcement.
    pub stop_decision: Arc<AtomicI32>,
    /// While set, stop announcements fail with this status.
    pub stop_failure: Arc<Mutex<Option<Status>>>,
    /// While set, a stop announcement is answered only after a permit of `stop_gate`.
    pub block_stop: Arc<AtomicBool>,
    pub stop_gate: Arc<Semaphore>,
    /// While set, a stop announcement gets response headers and then neither a message nor an end.
    pub silent_stop: Arc<AtomicBool>,
    pub lost_ack: Arc<AtomicBool>,
    pub transient_complete: Arc<AtomicBool>,
    pub accepted: Arc<Mutex<BTreeMap<Vec<u8>, p::CompleteBuildRequest>>>,
    watches: Arc<Mutex<Vec<WatchConnection>>>,
    pub desired: Arc<Mutex<p::AssignmentSnapshot>>,
    pub watch_deadlines: Arc<Mutex<Vec<Option<String>>>>,
    pub watch_expiry_ms: Arc<std::sync::atomic::AtomicU64>,
    pub heartbeat_interval_ms: Arc<std::sync::atomic::AtomicU32>,
    pub readiness_generation: Arc<std::sync::atomic::AtomicU64>,
    /// While set, a readiness report of an accepted incarnation is answered as not applied: with
    /// generation 0.
    pub unapplied_readiness: Arc<AtomicBool>,
    /// The retained purge feed, ordered by sequence.
    pub purges: Arc<Mutex<Vec<p::CachePurge>>>,
    /// Highest sequence removed by retention; older positions have expired.
    pub purge_floor: Arc<std::sync::atomic::AtomicU64>,
    /// Entries returned per purge call when nonzero.
    pub purge_page: Arc<std::sync::atomic::AtomicU32>,
    /// While set, the next readiness report fails with this status after its last part.
    pub readiness_failure: Arc<Mutex<Option<Status>>>,
    /// The part count of every readiness report received.
    pub readiness_parts: Arc<Mutex<Vec<usize>>>,
    registrations: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
}

impl FakePlatform {
    pub async fn spawn() -> (
        Self,
        String,
        mpsc::UnboundedReceiver<Event>,
        CancellationToken,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let fake = Self {
            assignments: Default::default(),
            issued: Default::default(),
            registration_override: Default::default(),
            block_registration: Default::default(),
            registration_gate: Arc::new(Semaphore::new(0)),
            control_failure: Default::default(),
            block_completion: Default::default(),
            completion_override: Default::default(),
            receipt_mode: Default::default(),
            completion_gate: Arc::new(Semaphore::new(0)),
            block_progress: Default::default(),
            progress_gate: Arc::new(Semaphore::new(0)),
            events: tx,
            renew_decision: Arc::new(AtomicI32::new(p::LeaseDecision::Accepted as i32)),
            renew_delay_ms: Default::default(),
            block_renewal: Default::default(),
            renewal_gate: Arc::new(Semaphore::new(0)),
            renew_expiry: Default::default(),
            lifecycle_decision: Arc::new(AtomicI32::new(p::LifecycleDecision::Accepted as i32)),
            stop_decision: Arc::new(AtomicI32::new(p::LifecycleDecision::Accepted as i32)),
            stop_failure: Default::default(),
            block_stop: Default::default(),
            stop_gate: Arc::new(Semaphore::new(0)),
            silent_stop: Default::default(),
            lost_ack: Default::default(),
            transient_complete: Default::default(),
            accepted: Default::default(),
            watches: Default::default(),
            desired: Default::default(),
            watch_deadlines: Default::default(),
            watch_expiry_ms: Default::default(),
            heartbeat_interval_ms: Arc::new(std::sync::atomic::AtomicU32::new(20)),
            readiness_generation: Default::default(),
            unapplied_readiness: Default::default(),
            purges: Default::default(),
            purge_floor: Default::default(),
            purge_page: Default::default(),
            readiness_failure: Default::default(),
            readiness_parts: Default::default(),
            registrations: Default::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("https://{}", listener.local_addr().unwrap());
        let (stop, handle) = fake.serve(listener);
        (fake, endpoint, rx, stop, handle)
    }

    /// Serves this platform state, including node registrations, on `listener`.
    pub fn serve(
        &self,
        listener: tokio::net::TcpListener,
    ) -> (CancellationToken, tokio::task::JoinHandle<()>) {
        let stop = CancellationToken::new();
        let signal = stop.clone();
        let f = self.clone();
        let server_tls = tls().server();
        let handle = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .tls_config(server_tls)
                .unwrap()
                .add_service(Lifecycle {
                    silent_stop: f.silent_stop.clone(),
                    inner: p::engine_node_lifecycle_server::EngineNodeLifecycleServer::new(
                        f.clone(),
                    ),
                })
                .add_service(p::engine_fleet_server::EngineFleetServer::new(f.clone()))
                .add_service(p::build_coordinator_server::BuildCoordinatorServer::new(f))
                .serve_with_incoming_shutdown(
                    tokio_stream::wrappers::TcpListenerStream::new(listener),
                    signal.cancelled(),
                )
                .await
                .unwrap();
        });
        (stop, handle)
    }

    pub async fn publish(&self, snapshot: p::AssignmentSnapshot) {
        *self.desired.lock().unwrap() = snapshot.clone();
        let watches = self.watches.lock().unwrap().clone();
        for (node, tx) in watches {
            let mut s = snapshot.clone();
            s.node = Some(node);
            for part in corfedo_protocol::parts::pack(s) {
                let _ = tx.send(Ok(part)).await;
            }
        }
    }

    /// Sends `parts` as they are on every open assignment watch.
    pub async fn publish_parts(&self, parts: Vec<p::AssignmentPart>) {
        let watches = self.watches.lock().unwrap().clone();
        for (node, tx) in watches {
            for mut part in parts.clone() {
                part.node = Some(node.clone());
                let _ = tx.send(Ok(part)).await;
            }
        }
    }

    pub fn reconnect(&self) {
        self.watches.lock().unwrap().clear();
    }

    /// Ends every open assignment watch with `status`.
    pub async fn fail_watches(&self, status: Status) {
        let watches = std::mem::take(&mut *self.watches.lock().unwrap());
        for (_, tx) in watches {
            let _ = tx.send(Err(status.clone())).await;
        }
    }

    fn control(&self) -> Result<(), Status> {
        match &*self.control_failure.lock().unwrap() {
            Some(status) => Err(status.clone()),
            None => Ok(()),
        }
    }

    fn auth<T>(&self, r: &Request<T>) -> Result<(), Status> {
        if r.peer_certs().is_none_or(|c| c.is_empty()) {
            Err(Status::unauthenticated("engine certificate"))
        } else {
            Ok(())
        }
    }

    fn node(&self, n: &Option<p::NodeIdentity>) -> Result<(), Status> {
        let n = n.as_ref().ok_or_else(|| Status::invalid_argument("node"))?;
        if self.registrations.lock().unwrap().get(&n.node_id) == Some(&n.incarnation) {
            Ok(())
        } else {
            Err(Status::failed_precondition("incarnation"))
        }
    }
}

/// The lifecycle service of a [`FakePlatform`]. While `silent_stop` is set it answers a stop
/// announcement with response headers and a body that never yields.
#[derive(Clone)]
struct Lifecycle<S> {
    inner: S,
    silent_stop: Arc<AtomicBool>,
}

impl<S: tonic::server::NamedService> tonic::server::NamedService for Lifecycle<S> {
    const NAME: &'static str = S::NAME;
}
type Http<T> = tonic::codegen::http::Request<T>;
type HttpResponse = tonic::codegen::http::Response<tonic::body::Body>;
impl<S> tonic::codegen::Service<Http<tonic::body::Body>> for Lifecycle<S>
where
    S: tonic::codegen::Service<Http<tonic::body::Body>, Response = HttpResponse>,
    S::Future: Send + 'static,
{
    type Response = HttpResponse;
    type Error = S::Error;
    type Future = tonic::codegen::BoxFuture<HttpResponse, S::Error>;
    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Http<tonic::body::Body>) -> Self::Future {
        if self.silent_stop.load(Ordering::SeqCst) && request.uri().path().ends_with("/StopNode") {
            let silent = tonic::codec::EncodeBody::new_server(
                NoMessages,
                tokio_stream::pending::<Result<(), Status>>(),
                None,
                Default::default(),
                None,
            );
            let response = tonic::codegen::http::Response::builder()
                .header("content-type", "application/grpc")
                .body(tonic::body::Body::new(silent))
                .unwrap();
            return Box::pin(async move { Ok(response) });
        }
        Box::pin(self.inner.call(request))
    }
}

/// The encoder of a response body without messages.
struct NoMessages;
impl tonic::codec::Encoder for NoMessages {
    type Item = ();
    type Error = Status;
    fn encode(&mut self, _: (), _: &mut tonic::codec::EncodeBuf<'_>) -> Result<(), Status> {
        Ok(())
    }
}

pub fn expiry(seconds: u64) -> prost_types::Timestamp {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_secs(seconds);
    prost_types::Timestamp {
        seconds: d.as_secs() as i64,
        nanos: d.subsec_nanos() as i32,
    }
}

#[tonic::async_trait]
impl p::engine_node_lifecycle_server::EngineNodeLifecycle for FakePlatform {
    async fn register_node(
        &self,
        r: Request<p::RegisterNodeRequest>,
    ) -> Result<Response<p::RegisterNodeResponse>, Status> {
        self.control()?;
        self.auth(&r)?;
        let r = r.into_inner();
        let n = r.node.as_ref().unwrap();
        self.registrations
            .lock()
            .unwrap()
            .insert(n.node_id.clone(), n.incarnation.clone());
        assert_eq!(
            r.engine_release,
            corfedo_runtime::compatibility::ENGINE_RELEASE
        );
        // A search node lists version 2 beside 1; Control selects 1 for both roles.
        let protocol_version = 1;
        let supported = match p::NodeRole::try_from(r.role) {
            Ok(p::NodeRole::Search) => vec![1, 2],
            _ => vec![1],
        };
        assert_eq!(r.supported_protocol_versions, supported);
        assert_eq!(
            r.supported_artifact_formats,
            corfedo_runtime::compatibility::artifact_formats()
        );
        if let Some(p::register_node_request::Capacity::Search(search)) = &r.capacity {
            assert_eq!(
                search.min_output_revision,
                corfedo_indexer::MIN_READ_OUTPUT_REVISION
            );
        }
        self.events.send(Event::Register(r)).unwrap();
        if self.block_registration.load(Ordering::SeqCst) {
            self.registration_gate.acquire().await.unwrap().forget();
        }
        if let Some(response) = *self.registration_override.lock().unwrap() {
            return Ok(Response::new(response));
        }
        Ok(Response::new(p::RegisterNodeResponse {
            selection: Some(p::EngineCompatibilitySelection {
                protocol_version,
                artifact_format: 1,
            }),
            rejection_reason: p::RegistrationRejectionReason::Unspecified as i32,
            decision: p::LifecycleDecision::Accepted as i32,
            heartbeat_interval_ms: self.heartbeat_interval_ms.load(Ordering::SeqCst),
        }))
    }

    async fn heartbeat(
        &self,
        r: Request<p::HeartbeatRequest>,
    ) -> Result<Response<p::HeartbeatResponse>, Status> {
        self.control()?;
        self.auth(&r)?;
        self.node(&r.get_ref().node)?;
        self.events.send(Event::Heartbeat(r.into_inner())).unwrap();
        Ok(Response::new(p::HeartbeatResponse {
            decision: self
                .lifecycle_decision
                .swap(p::LifecycleDecision::Accepted as i32, Ordering::SeqCst),
            heartbeat_interval_ms: self.heartbeat_interval_ms.load(Ordering::SeqCst),
        }))
    }

    async fn stop_node(
        &self,
        r: Request<p::StopNodeRequest>,
    ) -> Result<Response<p::StopNodeResponse>, Status> {
        self.auth(&r)?;
        self.events.send(Event::Stop(r.into_inner())).unwrap();
        if self.block_stop.load(Ordering::SeqCst) {
            self.stop_gate.acquire().await.unwrap().forget();
        }
        if let Some(status) = &*self.stop_failure.lock().unwrap() {
            return Err(status.clone());
        }
        Ok(Response::new(p::StopNodeResponse {
            decision: self.stop_decision.load(Ordering::SeqCst),
        }))
    }
}

#[tonic::async_trait]
impl p::engine_fleet_server::EngineFleet for FakePlatform {
    type WatchAssignmentsStream =
        tokio_stream::wrappers::ReceiverStream<Result<p::AssignmentPart, Status>>;
    async fn watch_assignments(
        &self,
        r: Request<p::WatchAssignmentsRequest>,
    ) -> Result<Response<Self::WatchAssignmentsStream>, Status> {
        self.auth(&r)?;
        self.node(&r.get_ref().node)?;
        let deadline = r
            .metadata()
            .get("grpc-timeout")
            .map(|v| v.to_str().unwrap().to_owned());
        self.watch_deadlines.lock().unwrap().push(deadline.clone());
        let (tx, rx) = mpsc::channel(corfedo_protocol::parts::MAX_PARTS + 8);
        let forced = self.watch_expiry_ms.load(Ordering::SeqCst);
        let timeout = deadline
            .map(|d| {
                let (value, unit) = d.split_at(d.len() - 1);
                let value: u64 = value.parse().unwrap();
                match unit {
                    "H" => Duration::from_secs(value * 3600),
                    "M" => Duration::from_secs(value * 60),
                    "S" => Duration::from_secs(value),
                    "m" => Duration::from_millis(value),
                    "u" => Duration::from_micros(value),
                    "n" => Duration::from_nanos(value),
                    _ => panic!("invalid gRPC timeout"),
                }
            })
            .or_else(|| (forced > 0).then(|| Duration::from_millis(forced)));
        if let Some(timeout) = timeout {
            let expire = tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                let _ = expire
                    .send(Err(Status::deadline_exceeded("controlled watch expiry")))
                    .await;
            });
        }
        let node = r.into_inner().node.unwrap();
        let mut desired = self.desired.lock().unwrap().clone();
        desired.node = Some(node.clone());
        if desired.snapshot_revision > 0 {
            for part in corfedo_protocol::parts::pack(desired) {
                tx.send(Ok(part)).await.unwrap();
            }
        }
        self.watches.lock().unwrap().push((node, tx));
        self.events.send(Event::Watch).unwrap();
        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            rx,
        )))
    }

    async fn report_readiness(
        &self,
        r: Request<tonic::Streaming<p::ReadinessPart>>,
    ) -> Result<Response<p::ReportReadinessResponse>, Status> {
        self.auth(&r)?;
        let mut stream = r.into_inner();
        let mut report: Option<p::ReportReadinessRequest> = None;
        let mut parts = 0;
        while let Some(part) = stream.message().await? {
            parts += 1;
            match &mut report {
                None => {
                    report = Some(p::ReportReadinessRequest {
                        node: part.node,
                        snapshot_revision: part.snapshot_revision,
                        artifacts: part.artifacts,
                        refusal: part.refusal,
                    })
                }
                Some(r) => {
                    assert_eq!(part.node, r.node);
                    assert_eq!(part.snapshot_revision, r.snapshot_revision);
                    assert!(part.refusal.is_none(), "a refusal after the first part");
                    r.artifacts.extend(part.artifacts);
                }
            }
        }
        let report = report.ok_or_else(|| Status::invalid_argument("empty readiness report"))?;
        self.readiness_parts.lock().unwrap().push(parts);
        if let Some(status) = self.readiness_failure.lock().unwrap().take() {
            self.events.send(Event::ReadyFailed(report)).unwrap();
            return Err(status);
        }
        // Assignment revision determines report freshness, not incarnation acceptance.
        let accepted = self.node(&report.node).is_ok();
        self.events.send(Event::Ready(report)).unwrap();
        let applied = accepted && !self.unapplied_readiness.load(Ordering::SeqCst);
        let readiness_generation = if applied {
            self.readiness_generation.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            0
        };
        Ok(Response::new(p::ReportReadinessResponse {
            incarnation_accepted: accepted,
            readiness_generation,
        }))
    }
}

#[tonic::async_trait]
impl p::build_coordinator_server::BuildCoordinator for FakePlatform {
    async fn claim_builds(
        &self,
        r: Request<p::ClaimBuildsRequest>,
    ) -> Result<Response<p::ClaimBuildsResponse>, Status> {
        self.control()?;
        self.auth(&r)?;
        self.node(&r.get_ref().node)?;
        let slots = r.into_inner().available_slots;
        self.events.send(Event::Claim(slots)).unwrap();
        let mut queue = self.assignments.lock().unwrap();
        let n = (slots as usize).min(queue.len());
        let assignments: Vec<_> = queue.drain(..n).collect();
        for a in &assignments {
            let b = a.content.as_ref().unwrap().build.as_ref().unwrap();
            self.issued
                .lock()
                .unwrap()
                .insert(b.build_id.to_vec(), b.attempt);
        }
        Ok(Response::new(p::ClaimBuildsResponse {
            assignments,
            retry_after_ms: 20,
        }))
    }

    async fn renew_build_lease(
        &self,
        r: Request<p::RenewBuildLeaseRequest>,
    ) -> Result<Response<p::RenewBuildLeaseResponse>, Status> {
        self.auth(&r)?;
        let authority = r.into_inner().authority.unwrap();
        self.node(&authority.node)?;
        self.events.send(Event::Renew(authority)).unwrap();
        if self.block_renewal.load(Ordering::SeqCst) {
            self.renewal_gate.acquire().await.unwrap().forget();
        }
        tokio::time::sleep(Duration::from_millis(
            self.renew_delay_ms.load(Ordering::SeqCst),
        ))
        .await;
        Ok(Response::new(p::RenewBuildLeaseResponse {
            decision: self.renew_decision.load(Ordering::SeqCst),
            expires_at: Some(
                self.renew_expiry
                    .lock()
                    .unwrap()
                    .unwrap_or_else(|| expiry(60)),
            ),
        }))
    }

    async fn report_build_progress(
        &self,
        r: Request<p::ReportBuildProgressRequest>,
    ) -> Result<Response<p::ReportBuildProgressResponse>, Status> {
        self.auth(&r)?;
        self.events.send(Event::Progress(r.into_inner())).unwrap();
        if self.block_progress.load(Ordering::SeqCst) {
            self.progress_gate.acquire().await.unwrap().forget();
        }
        Ok(Response::new(p::ReportBuildProgressResponse {
            decision: self.renew_decision.load(Ordering::SeqCst),
        }))
    }

    async fn list_cache_purges(
        &self,
        r: Request<p::ListCachePurgesRequest>,
    ) -> Result<Response<p::ListCachePurgesResponse>, Status> {
        self.purge_page(r).await
    }

    async fn complete_build(
        &self,
        r: Request<p::CompleteBuildRequest>,
    ) -> Result<Response<p::CompleteBuildResponse>, Status> {
        self.auth(&r)?;
        let r = r.into_inner();
        let _: BuildCompletion = (&r)
            .try_into()
            .map_err(|_| Status::invalid_argument("completion"))?;
        self.events.send(Event::Complete(r.clone())).unwrap();
        if self.block_completion.load(Ordering::SeqCst) {
            self.completion_gate.acquire().await.unwrap().forget();
        }
        if self.transient_complete.load(Ordering::SeqCst) {
            return Err(Status::unavailable("controlled report failure"));
        }
        if let Some(response) = *self.completion_override.lock().unwrap() {
            return Ok(Response::new(response));
        }
        let mut accepted = self.accepted.lock().unwrap();
        let decision = if let Some(old) = accepted.get(&r.completion_id) {
            if old == &r {
                if self.receipt_mode.load(Ordering::SeqCst) {
                    p::CompletionDecision::Received
                } else {
                    p::CompletionDecision::AlreadyAccepted
                }
            } else {
                p::CompletionDecision::Conflict
            }
        } else if self.renew_decision.load(Ordering::SeqCst) != p::LeaseDecision::Accepted as i32
            || {
                let a = r.authority.as_ref().unwrap();
                let b = a.build.as_ref().unwrap();
                self.issued.lock().unwrap().get(&b.build_id[..]) != Some(&b.attempt)
            }
        {
            p::CompletionDecision::Fenced
        } else {
            accepted.insert(r.completion_id.clone(), r);
            if self.receipt_mode.load(Ordering::SeqCst) {
                p::CompletionDecision::Received
            } else {
                p::CompletionDecision::AlreadyAccepted
            }
        };
        if self.lost_ack.swap(false, Ordering::SeqCst) {
            return Err(Status::unavailable("controlled lost ACK"));
        }
        Ok(Response::new(p::CompleteBuildResponse {
            decision: decision as i32,
        }))
    }
}

impl FakePlatform {
    async fn purge_page(
        &self,
        r: Request<p::ListCachePurgesRequest>,
    ) -> Result<Response<p::ListCachePurgesResponse>, Status> {
        self.control()?;
        self.auth(&r)?;
        self.node(&r.get_ref().node)?;
        let r = r.into_inner();
        self.events.send(Event::Purges(r.after_sequence)).unwrap();
        let floor = self.purge_floor.load(Ordering::SeqCst);
        let purges = self.purges.lock().unwrap();
        let latest_sequence = purges.last().map_or(floor, |p| p.sequence.max(floor));
        let Some(after) = r.after_sequence else {
            return Ok(Response::new(p::ListCachePurgesResponse {
                latest_sequence,
                ..Default::default()
            }));
        };
        if after < floor {
            return Ok(Response::new(p::ListCachePurgesResponse {
                latest_sequence,
                position_expired: true,
                ..Default::default()
            }));
        }
        let mut page = r.page_size as usize;
        let cap = self.purge_page.load(Ordering::SeqCst) as usize;
        if cap > 0 {
            page = page.min(cap);
        }
        let remaining: Vec<_> = purges.iter().filter(|p| p.sequence > after).collect();
        Ok(Response::new(p::ListCachePurgesResponse {
            more: remaining.len() > page,
            purges: remaining.into_iter().take(page).cloned().collect(),
            latest_sequence,
            position_expired: false,
        }))
    }
}

pub async fn event(
    rx: &mut mpsc::UnboundedReceiver<Event>,
    predicate: impl Fn(&Event) -> bool,
) -> Event {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let e = rx.recv().await.expect("event channel");
            if predicate(&e) {
                return e;
            }
        }
    })
    .await
    .expect("event watchdog")
}

pub struct GateStorage {
    pub inner: Arc<dyn corfedo_storage::ArtifactStorage>,
    pub entered: mpsc::UnboundedSender<ArtifactReference>,
    pub gate: Semaphore,
    pub fail: Option<ArtifactKind>,
    pub downloads: AtomicBool,
    pub uploads: std::sync::atomic::AtomicUsize,
    pub cancellations: Mutex<Vec<WorkCancellation>>,
}

impl GateStorage {
    pub fn new(
        inner: Arc<dyn corfedo_storage::ArtifactStorage>,
        fail: Option<ArtifactKind>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<ArtifactReference>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                inner,
                entered: tx,
                gate: Semaphore::new(0),
                fail,
                downloads: AtomicBool::new(false),
                uploads: Default::default(),
                cancellations: Default::default(),
            }),
            rx,
        )
    }
}

#[async_trait::async_trait]
impl corfedo_storage::ArtifactStorage for GateStorage {
    fn backend(&self) -> &str {
        self.inner.backend()
    }

    async fn head(
        &self,
        key: &StorageKey,
    ) -> Result<corfedo_storage::ObjectMeta, corfedo_storage::StorageError> {
        self.inner.head(key).await
    }

    async fn publish_cancellable(
        &self,
        path: &Path,
        r: &ArtifactReference,
        cancel: WorkCancellation,
    ) -> Result<(), corfedo_storage::StorageError> {
        self.cancellations.lock().unwrap().push(cancel.clone());
        corfedo_storage::check_cancel(&cancel)?;
        self.publish(path, r).await?;
        corfedo_storage::check_cancel(&cancel)
    }

    async fn publish(
        &self,
        path: &Path,
        r: &ArtifactReference,
    ) -> Result<(), corfedo_storage::StorageError> {
        self.uploads.fetch_add(1, Ordering::SeqCst);
        let _ = self.entered.send(r.clone());
        if self.fail == Some(r.kind()) {
            return Err(corfedo_storage::StorageError::Retryable(
                "controlled publication failure".into(),
            ));
        }
        self.gate.acquire().await.unwrap().forget();
        self.inner.publish(path, r).await
    }

    async fn download(
        &self,
        r: &ArtifactReference,
        path: &Path,
    ) -> Result<(), corfedo_storage::StorageError> {
        if self.downloads.load(Ordering::SeqCst) {
            let _ = self.entered.send(r.clone());
            self.gate.acquire().await.unwrap().forget();
        }
        self.inner.download(r, path).await
    }

    async fn delete(&self, key: &StorageKey) -> Result<(), corfedo_storage::StorageError> {
        self.inner.delete(key).await
    }
}

/// Committer date of the fixture's exact commit; its author date is a year earlier.
pub const FIXTURE_COMMITTED_AT: i64 = 1_760_967_125;
pub fn git_fixture(root: &Path) -> (String, String, String) {
    let path = root.join("git");
    std::fs::create_dir_all(&path).unwrap();
    let run = |args: &[&str], dates: Option<(i64, i64)>| {
        let mut command = std::process::Command::new("git");
        command
            .args(args)
            .current_dir(&path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        if let Some((author, committer)) = dates {
            command
                .env("GIT_AUTHOR_DATE", format!("@{author} +0200"))
                .env("GIT_COMMITTER_DATE", format!("@{committer} +0200"));
        }
        let out = command.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    run(&["init", "-q"], None);
    run(&["config", "user.name", "Corfedo Fixture"], None);
    run(&["config", "user.email", "fixture@corfedo.invalid"], None);
    std::fs::write(
        path.join("lib.rs"),
        "pub fn exact_revision() -> bool { true }\n",
    )
    .unwrap();
    run(&["add", "."], None);
    run(
        &["commit", "-qm", "fixture"],
        Some((FIXTURE_COMMITTED_AT - 365 * 86_400, FIXTURE_COMMITTED_AT)),
    );
    let exact = run(&["rev-parse", "HEAD"], None);
    std::fs::write(path.join("lib.rs"), "pub fn moving_tip() {}\n").unwrap();
    run(
        &["commit", "-qam", "tip"],
        Some((FIXTURE_COMMITTED_AT + 60, FIXTURE_COMMITTED_AT + 60)),
    );
    let tip = run(&["rev-parse", "HEAD"], None);
    (
        url::Url::from_file_path(path).unwrap().to_string(),
        exact,
        tip,
    )
}

pub fn assignment(url: String, revision: &str, id: u128) -> p::BuildAssignment {
    p::BuildAssignment {
        content: Some((&content(id, revision)).into()),
        lease: Some(p::Lease {
            expires_at: Some(expiry(60)),
        }),
        clone_configuration: Some(p::CloneConfiguration {
            url,
            fetch_ref: None,
            credential: None,
        }),
        policy: Some(p::ExtractionPolicy {
            base_excludes: vec!["**/.git/**".into()],
            exclude_overrides: vec![],
            include_overrides: vec![],
            include_dependency_files: true,
            max_file_bytes: 1024 * 1024,
            max_dependency_file_bytes: 8 * 1024 * 1024,
            max_partition_bytes: 8 * 1024 * 1024,
            identifier_budget_per_module: 4096,
            import_budget_per_module: 4096,
            dependencies_enabled: true,
            mask_credentials: true,
            stored_patterns: vec!["**/*.lock".into()],
            dense_min_file_bytes: 32 * 1024,
            dense_long_line_bytes: 20_000,
            dense_long_line_percent: 30,
            dense_encoded_percent: 30,
        }),
        repository_name: "corfedo-fixture".into(),
        output_backend: "local".into(),
        output_key_prefix: format!("builds/{id}"),
        max_output_bytes: 64 * 1024 * 1024,
        credential_fingerprint_key: vec![7; 32],
    }
}

pub fn incompatible_registration_responses() -> Vec<p::RegisterNodeResponse> {
    let mut responses: Vec<_> = [
        p::RegistrationRejectionReason::MissingCapabilities,
        p::RegistrationRejectionReason::InvalidCapabilities,
        p::RegistrationRejectionReason::UnsupportedProtocol,
        p::RegistrationRejectionReason::UnsupportedArtifactFormat,
        p::RegistrationRejectionReason::UnsupportedOutputRevision,
    ]
    .into_iter()
    .map(|reason| p::RegisterNodeResponse {
        decision: p::LifecycleDecision::Rejected as i32,
        rejection_reason: reason as i32,
        ..Default::default()
    })
    .collect();
    for selection in [
        None,
        Some(p::EngineCompatibilitySelection {
            protocol_version: 99,
            artifact_format: 1,
        }),
        Some(p::EngineCompatibilitySelection {
            protocol_version: 1,
            artifact_format: 99,
        }),
    ] {
        responses.push(p::RegisterNodeResponse {
            decision: p::LifecycleDecision::Accepted as i32,
            heartbeat_interval_ms: 20,
            selection,
            ..Default::default()
        });
    }
    responses
}

/// A request bounded by `timeout`, as a Gateway sends them.
pub fn request<T>(body: T, timeout: Duration) -> Request<T> {
    let mut request = Request::new(body);
    request.set_timeout(timeout);
    request
}

/// The workload credentials `common` names for a process of `role`.
pub fn credentials(
    common: &CommonConfig,
    role: corfedo_runtime::identity::EngineRole,
) -> Arc<corfedo_runtime::identity::Credentials> {
    corfedo_runtime::identity::Credentials::load(common.identity_files(), role).unwrap()
}

/// The workload credentials of the search node `config` describes.
pub fn search_credentials(config: &SearchConfig) -> Arc<corfedo_runtime::identity::Credentials> {
    credentials(
        &config.common,
        corfedo_runtime::identity::EngineRole::Search,
    )
}

/// A platform client of the process `common` describes.
pub fn platform(
    common: &CommonConfig,
    role: corfedo_runtime::identity::EngineRole,
) -> corfedo_runtime::Platform {
    corfedo_runtime::Platform::connect(common, credentials(common, role)).unwrap()
}

/// The workload credentials of the search node `corfedo-test`.
pub fn search_identity() -> Arc<corfedo_runtime::identity::Credentials> {
    credentials(
        &common(Path::new("/")),
        corfedo_runtime::identity::EngineRole::Search,
    )
}
