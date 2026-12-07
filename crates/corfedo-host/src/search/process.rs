//! Search node process composition: workload identity, storage, platform control and gRPC serving.
use super::{
    Node, control,
    server::{Services, serve},
};
use anyhow::{Result, ensure};
use corfedo_runtime::{
    Platform, SearchConfig, certificates, durable,
    identity::{Credentials, EngineRole},
    readiness::Readiness,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Runs a validated search node until `stop` is cancelled. The listener keeps accepting until the node has told
/// Control of the stop; the process ends after the running requests.
///
/// The caller owns configuration loading, telemetry installation and signal handling.
pub async fn run(config: SearchConfig, stop: CancellationToken) -> Result<()> {
    config.validate()?;
    // The first start-up steps: a start that fails in a later one has published that the process is not ready
    // and not loaded, so nothing reads the readiness of the directory's previous process.
    let lock = durable::DirectoryLock::acquire(&config.common.data_dir)?;
    let readiness = Arc::new(Readiness::open(&config.common.data_dir));
    let credentials = Credentials::load(config.common.identity_files(), EngineRole::Search)?;
    config.validate_trust_domain(&credentials.trust_domain())?;
    let stores = corfedo_runtime::storage::factory(&config.common.storage).await?;
    let platform = Platform::connect(&config.common, credentials.clone())?;
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let certificates = certificates::watched(&config.common, true);
    let node =
        tokio::task::spawn_blocking(move || Node::open_locked(config, stores, lock, readiness))
            .await??;
    ensure!(
        node.identity.id.as_str() == credentials.node_id(),
        "the workload certificate changed while the node started"
    );
    let reload = credentials.clone().monitor(
        certificates::Checker::new("search", certificates),
        node.readiness.clone(),
        stop.clone(),
    );
    let c = &node.config;
    tracing::info!(name: "corfedo_node_started", node = node.identity.id.as_str(),
        incarnation = %node.identity.incarnation,
        release = corfedo_runtime::compatibility::ENGINE_RELEASE,
        max_memory_bytes = c.max_memory_bytes, memory_headroom_bytes = c.memory_headroom(),
        managed_memory_bytes = c.managed_memory_bytes(),
        overlap_pool_bytes = c.overlap_pool(), max_disk_bytes = c.max_disk_bytes,
        loads = c.loads, transfer_bytes = c.transfer_bytes, compute_slots = c.compute_slots,
        ranking_slots = c.ranking_slots(),
        "search node started");
    let closing = CancellationToken::new();
    let mut serving = tokio::spawn(serve(
        Services { node: node.clone() },
        listener,
        credentials,
        closing.clone(),
    ));
    let mut served = None;
    let result = control::run(node.clone(), platform, stop.clone(), async {
        closing.cancel();
        served = Some((&mut serving).await);
    })
    .await;
    stop.cancel();
    let _ = reload.await;
    node.drain().await;
    served.expect("the listener closed")??;
    result
}
