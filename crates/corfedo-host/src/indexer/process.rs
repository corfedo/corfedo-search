//! Indexing indexer process composition: workload identity, platform client, storage and build lifecycle.
use super::Indexer;
use anyhow::{Result, ensure};
use corfedo_runtime::{
    IndexerConfig, Platform, certificates, durable,
    identity::{Credentials, EngineRole},
    readiness::Readiness,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Runs a validated indexing indexer until `stop` is cancelled; its builds then end or are cancelled within the
/// shutdown grace. It sends Control nothing at its stop.
///
/// The caller owns configuration loading, telemetry installation and signal handling.
pub async fn run(config: IndexerConfig, stop: CancellationToken) -> Result<()> {
    config.validate()?;
    // The first start-up steps: a start that fails in a later one has published that the process is not ready,
    // so nothing reads the readiness of the directory's previous process.
    let lock = durable::DirectoryLock::acquire(&config.common.data_dir)?;
    let readiness = Arc::new(Readiness::open(&config.common.data_dir));
    let credentials = Credentials::load(config.common.identity_files(), EngineRole::Indexer)?;
    config
        .common
        .validate_trust_domain(&credentials.trust_domain())?;
    let platform = Platform::connect(&config.common, credentials.clone())?;
    let stores = corfedo_runtime::storage::factory(&config.common.storage).await?;
    let watched = certificates::watched(&config.common, false);
    let indexer = tokio::task::spawn_blocking(move || {
        Indexer::open_locked(config, platform, stores, lock, readiness)
    })
    .await??;
    ensure!(
        indexer.identity.id.as_str() == credentials.node_id(),
        "the workload certificate changed while the indexer started"
    );
    let checks = stop.child_token();
    let reload = credentials.monitor(
        certificates::Checker::new("indexer", watched),
        indexer.readiness.clone(),
        checks.clone(),
    );
    let result = indexer.run(stop).await;
    checks.cancel();
    let _ = reload.await;
    result
}
